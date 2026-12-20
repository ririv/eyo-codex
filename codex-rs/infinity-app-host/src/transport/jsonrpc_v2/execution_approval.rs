//! Owns the live confirmation and native connector exchanges independently of the page.

use super::host_interaction;
use super::{JsonRpcState, UNIFFI_CONNECTION_ID};
use codex_protocol::ThreadId;
use codex_utils_path_uri::PathUri;
use infinity_execution_environments::actions::{Decision, Prompt, Provider};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::sync::oneshot;
use uuid::Uuid;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PendingApproval {
    pub(crate) request_id: Uuid,
    pub(crate) thread_id: ThreadId,
    pub(crate) turn_id: String,
    request: Prompt,
}

struct Approval {
    view: PendingApproval,
    reply: oneshot::Sender<Decision>,
}

enum NativeRequest {
    Waiting(oneshot::Sender<Result<(), String>>),
    Claimed(oneshot::Sender<Result<(), String>>),
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BindingUpdate {
    pub(crate) revision: Uuid,
    pub(crate) cwd: PathUri,
    pub(crate) provider: Option<Provider>,
}

#[derive(Default)]
pub(crate) struct ExecutionApprovals {
    pending: Mutex<HashMap<Uuid, Approval>>,
    native: Mutex<HashMap<Uuid, NativeRequest>>,
    bindings: Mutex<HashMap<ThreadId, BindingUpdate>>,
}

impl ExecutionApprovals {
    pub(crate) fn snapshot(&self, thread: ThreadId) -> Option<PendingApproval> {
        self.pending
            .lock()
            .unwrap()
            .values()
            .find(|approval| approval.view.thread_id == thread)
            .map(|approval| approval.view.clone())
    }

    pub(crate) fn decide(
        &self,
        thread: ThreadId,
        id: Uuid,
        decision: Decision,
    ) -> Result<(), &'static str> {
        let mut pending = self.pending.lock().unwrap();
        pending
            .get(&id)
            .filter(|approval| approval.view.thread_id == thread)
            .ok_or("执行环境确认已结束")?;
        pending
            .remove(&id)
            .expect("已核对审批")
            .reply
            .send(decision)
            .map_err(|_| "发起确认的轮次已结束")
    }

    pub(crate) fn binding(&self, thread: ThreadId) -> Option<BindingUpdate> {
        self.bindings.lock().unwrap().get(&thread).cloned()
    }

    pub(crate) fn acknowledge_binding(&self, thread: ThreadId, revision: Uuid) {
        let mut bindings = self.bindings.lock().unwrap();
        if bindings
            .get(&thread)
            .is_some_and(|update| update.revision == revision)
        {
            bindings.remove(&thread);
        }
    }

    pub(crate) fn claim_native(&self, id: Uuid) -> bool {
        let mut requests = self.native.lock().unwrap();
        match requests.remove(&id) {
            Some(NativeRequest::Waiting(reply)) => {
                requests.insert(id, NativeRequest::Claimed(reply));
                true
            }
            Some(claimed @ NativeRequest::Claimed(_)) => {
                requests.insert(id, claimed);
                false
            }
            None => false,
        }
    }

    pub(crate) fn native_result(
        &self,
        id: Uuid,
        result: Result<(), String>,
    ) -> Result<(), &'static str> {
        let mut native = self.native.lock().unwrap();
        match native.remove(&id) {
            Some(NativeRequest::Claimed(reply)) => {
                reply.send(result).map_err(|_| "发起连接的轮次已结束")
            }
            Some(waiting @ NativeRequest::Waiting(_)) => {
                native.insert(id, waiting);
                Err("原生环境连接请求尚未领取")
            }
            None => Err("原生环境连接请求已结束"),
        }
    }
}

fn emit(state: &JsonRpcState, method: &str, params: Value) {
    state.hub().emit_payload_for_connection(
        json!({"jsonrpc":"2.0", "method":method, "params":params}).to_string(),
        UNIFFI_CONNECTION_ID,
    );
}

pub(crate) fn publish_binding(
    state: &JsonRpcState,
    thread: ThreadId,
    cwd: PathUri,
    provider: Option<Provider>,
) {
    state.execution_approvals.bindings.lock().unwrap().insert(
        thread,
        BindingUpdate {
            revision: Uuid::new_v4(),
            cwd,
            provider,
        },
    );
    host_interaction::changed(state, thread);
}

pub(crate) fn provider_connected(state: &JsonRpcState, thread: ThreadId, provider: Provider) {
    emit(
        state,
        "host/executionProviderConnected",
        json!({"threadId":thread, "provider":provider}),
    );
    host_interaction::changed(state, thread);
}

pub(crate) async fn confirm(
    state: &Arc<JsonRpcState>,
    thread: ThreadId,
    turn_id: String,
    request: Prompt,
) -> Result<Decision, String> {
    if !state.connection_subscribed_to(UNIFFI_CONNECTION_ID, &thread.to_string()) {
        return Err("当前会话没有已连接的本机审批界面".to_owned());
    }
    let (reply, receive) = oneshot::channel();
    let id = Uuid::new_v4();
    {
        let mut pending = state.execution_approvals.pending.lock().unwrap();
        if pending
            .values()
            .any(|approval| approval.view.thread_id == thread)
        {
            return Err("该会话已有执行环境确认待处理".to_owned());
        }
        pending.insert(
            id,
            Approval {
                view: PendingApproval {
                    request_id: id,
                    thread_id: thread,
                    turn_id,
                    request,
                },
                reply,
            },
        );
    }
    let guard = ScopeGuard {
        state,
        exchange: Exchange::Approval { id, thread },
    };
    host_interaction::changed(state, thread);
    let result = receive.await.map_err(|_| "执行环境确认已结束".to_owned());
    drop(guard);
    result
}

pub(crate) async fn connect_platform(
    state: &Arc<JsonRpcState>,
    provider_id: String,
) -> Result<(), String> {
    let (reply, receive) = oneshot::channel();
    let id = Uuid::new_v4();
    state
        .execution_approvals
        .native
        .lock()
        .unwrap()
        .insert(id, NativeRequest::Waiting(reply));
    let _guard = ScopeGuard {
        state,
        exchange: Exchange::Native(id),
    };
    emit(
        state,
        "host/nativeExecutionProviderConnect",
        json!({"requestId":id, "providerId":provider_id}),
    );
    tokio::time::timeout(std::time::Duration::from_secs(30), receive)
        .await
        .map_err(|_| "等待 Android 连接执行环境超时".to_owned())?
        .map_err(|_| "Android 执行环境连接请求已结束".to_owned())?
}

enum Exchange {
    Approval { id: Uuid, thread: ThreadId },
    Native(Uuid),
}

struct ScopeGuard<'a> {
    state: &'a JsonRpcState,
    exchange: Exchange,
}

impl Drop for ScopeGuard<'_> {
    fn drop(&mut self) {
        let approvals = &self.state.execution_approvals;
        match self.exchange {
            Exchange::Approval { id, thread } => {
                approvals.pending.lock().unwrap().remove(&id);
                host_interaction::changed(self.state, thread);
            }
            Exchange::Native(id) => {
                approvals.native.lock().unwrap().remove(&id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn native_connect_is_claimed_at_most_once() {
        let approvals = ExecutionApprovals::default();
        let id = Uuid::new_v4();
        let (reply, receive) = oneshot::channel();
        approvals
            .native
            .lock()
            .unwrap()
            .insert(id, NativeRequest::Waiting(reply));
        assert!(approvals.claim_native(id));
        assert!(!approvals.claim_native(id));
        approvals.native_result(id, Ok(())).unwrap();
        assert!(receive.await.unwrap().is_ok());
        assert!(!approvals.claim_native(id));
    }

    #[test]
    fn acknowledging_an_older_binding_preserves_the_latest_update() {
        let approvals = ExecutionApprovals::default();
        let thread = ThreadId::new();
        let revision = Uuid::new_v4();
        approvals.bindings.lock().unwrap().insert(
            thread,
            BindingUpdate {
                revision,
                cwd: PathUri::parse("file:///home").unwrap(),
                provider: None,
            },
        );
        approvals.acknowledge_binding(thread, Uuid::new_v4());
        assert_eq!(approvals.binding(thread).unwrap().revision, revision);
        approvals.acknowledge_binding(thread, revision);
        assert!(approvals.binding(thread).is_none());
    }
}

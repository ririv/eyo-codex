//! 管理线程下一轮的模型选择，不改变已经开始的轮次。

use super::{INVALID_REQUEST_ERROR_CODE, JsonRpcState, jsonrpc_error, jsonrpc_response};
use crate::domain::thread_workspaces::Admission;
use codex_app_server_protocol::{JSONRPCErrorError, JSONRPCMessage, RequestId};
use codex_core::{CodexThread, ThreadConfigSnapshot};
use codex_extension_api::{
    ExtensionFuture, ThreadIdleCause, ThreadIdleInput, ThreadLifecycleContributor,
};
use codex_protocol::ThreadId;
use codex_protocol::config_types::CollaborationMode;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::protocol::{AgentStatus, ThreadSettingsOverrides};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Selection {
    thread_id: ThreadId,
    model: String,
    model_provider: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    service_tier: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    reasoning_effort: Option<ReasoningEffort>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ContextParams {
    pub(crate) thread_id: ThreadId,
}

#[derive(Clone, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum Change {
    Pending { selection: Selection },
    Applying { selection: Selection },
    Failed { selection: Selection },
}

struct Entry {
    change: Change,
    connection: u64,
}

#[derive(Default)]
pub(crate) struct ModelSelections(Mutex<HashMap<ThreadId, Entry>>);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Context {
    model: String,
    model_provider: String,
    reasoning_effort: Option<ReasoningEffort>,
    service_tier: Option<String>,
    collaboration_mode: CollaborationMode,
    next: Option<Change>,
}

impl ModelSelections {
    pub(crate) fn allows_turn_start(&self, thread_id: ThreadId) -> bool {
        !self.0.lock().unwrap().contains_key(&thread_id)
    }

    pub(crate) fn admit_queued_turn(
        &self,
        admission: &Admission,
        thread_id: ThreadId,
    ) -> Option<tokio::sync::OwnedRwLockReadGuard<()>> {
        let permit = admission.try_submit(thread_id)?;
        (self.allows_turn_start(thread_id) && admission.restore_error(thread_id).is_none())
            .then_some(permit)
    }

    fn next(&self, thread_id: ThreadId) -> Option<Change> {
        self.0
            .lock()
            .unwrap()
            .get(&thread_id)
            .map(|entry| entry.change.clone())
    }

    fn put(&self, selection: Selection, connection: u64) -> Result<(), JSONRPCErrorError> {
        let mut entries = self.0.lock().unwrap();
        if matches!(
            entries.get(&selection.thread_id).map(|entry| &entry.change),
            Some(Change::Applying { .. })
        ) {
            return Err(blocked());
        }
        entries.insert(
            selection.thread_id,
            Entry {
                change: Change::Pending { selection },
                connection,
            },
        );
        Ok(())
    }

    fn publish(
        &self,
        admission: &Admission,
        selection: Selection,
        connection: u64,
    ) -> Result<tokio::sync::OwnedRwLockReadGuard<()>, JSONRPCErrorError> {
        let edit = admission
            .try_edit(selection.thread_id)
            .ok_or_else(|| error("正在提交消息或更新项目目录，请稍后再试"))?;
        self.put(selection, connection)?;
        // 发布后不再需要独占，但立即应用模型期间仍不允许修改工作目录。
        Ok(tokio::sync::OwnedRwLockWriteGuard::downgrade(edit))
    }

    fn claim(
        &self,
        thread_id: ThreadId,
        can_apply: impl FnOnce(&Selection) -> bool,
    ) -> Option<(Selection, u64)> {
        let mut entries = self.0.lock().unwrap();
        let entry = entries.get_mut(&thread_id)?;
        let Change::Pending { selection } = &entry.change else {
            return None;
        };
        if !can_apply(selection) {
            return None;
        }
        let selection = selection.clone();
        entry.change = Change::Applying {
            selection: selection.clone(),
        };
        Some((selection, entry.connection))
    }

    fn finish(&self, selection: Selection, succeeded: bool) {
        let mut entries = self.0.lock().unwrap();
        if succeeded {
            entries.remove(&selection.thread_id);
        } else if let Some(entry) = entries.get_mut(&selection.thread_id) {
            entry.change = Change::Failed { selection };
        }
    }
}

pub(crate) fn blocked() -> JSONRPCErrorError {
    error("请先完成下一轮模型切换")
}

fn error(message: impl Into<String>) -> JSONRPCErrorError {
    JSONRPCErrorError {
        code: INVALID_REQUEST_ERROR_CODE,
        message: message.into(),
        data: None,
    }
}

fn context(snapshot: ThreadConfigSnapshot, next: Option<Change>) -> Context {
    Context {
        model: snapshot.model,
        model_provider: snapshot.model_provider_id,
        reasoning_effort: snapshot.reasoning_effort,
        service_tier: snapshot.service_tier,
        collaboration_mode: snapshot.collaboration_mode,
        next,
    }
}

pub(super) async fn thread(state: &JsonRpcState, id: ThreadId) -> Result<Arc<CodexThread>, JSONRPCErrorError> {
    let manager = state
        .execution_thread_manager
        .get()
        .and_then(|manager| manager.upgrade())
        .ok_or_else(|| error("线程管理器未就绪"))?;
    manager
        .get_thread(id)
        .await
        .map_err(|err| error(err.to_string()))
}

pub(crate) async fn read(
    state: &JsonRpcState,
    request_id: RequestId,
    id: ThreadId,
) -> JSONRPCMessage {
    match thread(state, id).await {
        Ok(thread) => jsonrpc_response(
            request_id,
            context(
                thread.config_snapshot().await,
                state.model_selections.next(id),
            ),
        ),
        Err(err) => jsonrpc_error(request_id, err),
    }
}

pub(crate) async fn select(
    state: Arc<JsonRpcState>,
    request_id: RequestId,
    connection: u64,
    selection: Selection,
) -> JSONRPCMessage {
    async fn run(
        state: &Arc<JsonRpcState>,
        connection: u64,
        selection: Selection,
    ) -> Result<Context, JSONRPCErrorError> {
        if selection.model.trim().is_empty() || selection.model_provider.trim().is_empty() {
            return Err(error("必须明确选择模型和供应商"));
        }
        let id = selection.thread_id;
        thread(state, id).await?;
        let _lease =
            state
                .model_selections
                .publish(&state.workspace_admission, selection, connection)?;
        // 工作归宿主所有；网页关闭不能取消一个已经认领的应用。
        let owner = Arc::clone(state);
        tokio::spawn(async move { apply_if_ready(&owner, id).await })
            .await
            .map_err(|err| error(err.to_string()))??;
        let loaded = thread(state, id).await?;
        Ok(context(
            loaded.config_snapshot().await,
            state.model_selections.next(id),
        ))
    }
    match run(&state, connection, selection).await {
        Ok(context) => jsonrpc_response(request_id, context),
        Err(err) => jsonrpc_error(request_id, err),
    }
}

async fn apply_if_ready(state: &Arc<JsonRpcState>, id: ThreadId) -> Result<(), JSONRPCErrorError> {
    if !matches!(
        state.model_selections.next(id),
        Some(Change::Pending { .. })
    ) {
        return Ok(());
    }
    let Some(_lease) = state.workspace_admission.try_submit(id) else {
        // 目录更新释放写许可后会唤醒线程，届时使用新的工作目录。
        return Ok(());
    };
    let loaded = thread(state, id).await?;
    let snapshot = loaded.config_snapshot().await;
    let status = loaded.agent_status().await;
    let Some((claimed, connection)) = state.model_selections.claim(id, |selection| {
        snapshot.model_provider_id == selection.model_provider
            || !matches!(status, AgentStatus::Running)
    }) else {
        return Ok(());
    };
    let result = apply(state, loaded, snapshot, &claimed, connection).await;
    state.model_selections.finish(claimed, result.is_ok());
    state.notify_model_selection_changed(id, connection);
    if result.is_ok() && !matches!(status, AgentStatus::Interrupted) {
        if let Ok(thread) = thread(state, id).await {
            thread
                .emit_thread_idle_lifecycle_if_idle(ThreadIdleCause::Completed)
                .await;
        }
    }
    result
}

async fn apply(
    state: &JsonRpcState,
    mut loaded: Arc<CodexThread>,
    mut snapshot: ThreadConfigSnapshot,
    selection: &Selection,
    connection: u64,
) -> Result<(), JSONRPCErrorError> {
    if snapshot.model_provider_id != selection.model_provider {
        let params = codex_app_server_protocol::ThreadResumeParams {
            thread_id: selection.thread_id.to_string(),
            model: Some(selection.model.clone()),
            model_provider: Some(selection.model_provider.clone()),
            config: super::deepseek_search::for_provider_switch(
                &selection.model_provider,
                state.deepseek_search_rounds.responses_preference(),
            ),
            service_tier: Some(selection.service_tier.clone()),
            exclude_turns: true,
            ..Default::default()
        };
        if let JSONRPCMessage::Error(response) = state
            .upstream
            .reload_for_host(
                connection,
                params,
                codex_app_server::host_hooks::ThreadReloadMcpPolicy::PreserveUnchanged,
            )
            .await
        {
            return Err(response.error);
        }
        loaded = thread(state, selection.thread_id).await?;
        snapshot = loaded.config_snapshot().await;
        if snapshot.model_provider_id != selection.model_provider {
            return Err(error("未确认供应商切换"));
        }
    }
    let requested_tier = selection.service_tier.as_deref().unwrap_or("default");
    if snapshot.model != selection.model
        || snapshot.reasoning_effort != selection.reasoning_effort
        || snapshot.service_tier.as_deref().unwrap_or("default") != requested_tier
    {
        // 和上游 thread/settings/update 同用 Core 的 ThreadSettings 操作，并等待明确应答。
        loaded
            .update_thread_settings(ThreadSettingsOverrides {
                model: Some(selection.model.clone()),
                effort: Some(selection.reasoning_effort.clone()),
                service_tier: Some(selection.service_tier.clone()),
                ..Default::default()
            })
            .await
            .map_err(|err| error(err.to_string()))?;
        let confirmed = loaded.config_snapshot().await;
        if confirmed.model != selection.model
            || confirmed.reasoning_effort != selection.reasoning_effort
            || confirmed.service_tier.as_deref().unwrap_or("default") != requested_tier
        {
            return Err(error("未确认模型设置"));
        }
    }
    Ok(())
}

/// 空闲通知由 Core 提交；重载必须在独立任务中运行，不能阻塞原线程的结束流程。
pub(crate) struct ApplyModelSelectionOnIdle(pub(crate) std::sync::Weak<JsonRpcState>);

impl ThreadLifecycleContributor<codex_core::config::Config> for ApplyModelSelectionOnIdle {
    fn on_thread_idle<'a>(&'a self, input: ThreadIdleInput<'a>) -> ExtensionFuture<'a, ()> {
        let state = self.0.upgrade();
        let id = ThreadId::from_string(input.thread_store.level_id());
        Box::pin(async move {
            let (Some(state), Ok(id)) = (state, id) else {
                return;
            };
            if !matches!(
                state.model_selections.next(id),
                Some(Change::Pending { .. })
            ) {
                return;
            }
            tokio::spawn(async move {
                if let Err(error) = apply_if_ready(&state, id).await {
                    log::warn!("下一轮模型设置未应用：{id}: {}", error.message);
                }
            });
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selection(thread_id: ThreadId, model_provider: &str) -> Selection {
        Selection {
            thread_id,
            model: "chosen-model".into(),
            model_provider: model_provider.into(),
            service_tier: None,
            reasoning_effort: None,
        }
    }

    #[test]
    fn a_pending_or_failed_switch_holds_only_its_thread_until_confirmed() {
        let id = ThreadId::new();
        let other = ThreadId::new();
        let changes = ModelSelections::default();
        changes.put(selection(id, "first"), 0).unwrap();
        changes.put(selection(id, "latest"), 0).unwrap();
        assert!(changes.claim(id, |_| false).is_none());
        assert!(!changes.allows_turn_start(id));
        assert!(changes.allows_turn_start(other));

        let (chosen, _) = changes.claim(id, |_| true).unwrap();
        assert_eq!(chosen.model_provider, "latest");
        assert!(changes.claim(id, |_| true).is_none());
        changes.finish(chosen, false);
        assert!(matches!(changes.next(id), Some(Change::Failed { .. })));
        assert!(!changes.allows_turn_start(id));

        changes.put(selection(id, "retry"), 0).unwrap();
        let (retry, _) = changes.claim(id, |_| true).unwrap();
        changes.finish(retry, true);
        assert!(changes.allows_turn_start(id));
    }

    #[test]
    fn queued_start_and_model_selection_are_serialized_for_the_same_thread() {
        let id = ThreadId::new();
        let other = ThreadId::new();
        let admission = Admission::default();
        let changes = ModelSelections::default();

        let queued = changes.admit_queued_turn(&admission, id).unwrap();
        assert!(admission.try_edit(id).is_none());
        assert!(
            changes
                .publish(&admission, selection(id, "next"), 0)
                .is_err()
        );
        assert!(admission.try_edit(other).is_some());
        drop(queued);

        let applying = changes
            .publish(&admission, selection(id, "next"), 0)
            .unwrap();
        assert!(changes.admit_queued_turn(&admission, id).is_none());
        assert!(admission.try_edit(id).is_none());
        let (chosen, _) = changes.claim(id, |_| true).unwrap();
        changes.finish(chosen, true);
        drop(applying);
        assert!(changes.admit_queued_turn(&admission, id).is_some());
        admission.record_restore(id, Some("工作区恢复失败".into()));
        assert!(changes.admit_queued_turn(&admission, id).is_none());
    }
}

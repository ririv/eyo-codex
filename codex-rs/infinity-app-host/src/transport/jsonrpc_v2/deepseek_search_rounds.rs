//! Keeps DeepSeek search changes on turn boundaries without restarting the host.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak};

use codex_app_server_protocol::{JSONRPCErrorError, JSONRPCMessage, ThreadResumeParams};
use codex_core::config::Config;
use codex_extension_api::{
    ExtensionFuture, ThreadIdleCause, ThreadLifecycleContributor, ThreadReadyInput, ThreadStopInput,
};
use codex_protocol::{ThreadId, protocol::AgentStatus};
use infinity_model_provider::connection_settings::WireApi;
use tokio::sync::OwnedRwLockReadGuard;
use uuid::Uuid;

use super::{INVALID_REQUEST_ERROR_CODE, JsonRpcState, deepseek_search};

struct State {
    preference: bool,
    wire_api: WireApi,
    applied: HashMap<ThreadId, SearchRuntime>,
    queue_reloads: HashSet<ThreadId>,
}

#[derive(Clone, Copy)]
enum SearchRuntime {
    Loaded { enabled: bool, owner: Uuid },
    Reloading,
    ResumeNeeded,
}

impl SearchRuntime {
    fn needs_reload(self, preference: bool) -> bool {
        match self {
            Self::Loaded { enabled, .. } => enabled != preference,
            Self::Reloading | Self::ResumeNeeded => true,
        }
    }
}

pub(crate) struct SearchRounds(Mutex<State>);

struct SearchRuntimeOwner(Uuid);

impl Default for SearchRounds {
    fn default() -> Self {
        Self(Mutex::new(State {
            preference: true,
            wire_api: WireApi::Responses,
            applied: HashMap::new(),
            queue_reloads: HashSet::new(),
        }))
    }
}

impl SearchRounds {
    pub(crate) fn set_connection(&self, wire_api: WireApi, preference: bool) {
        let mut state = self.0.lock().unwrap();
        state.wire_api = wire_api;
        state.preference = preference;
    }

    pub(super) fn responses_preference(&self) -> Option<bool> {
        let state = self.0.lock().unwrap();
        match state.wire_api {
            WireApi::Responses => Some(state.preference),
            WireApi::Messages => None,
        }
    }

    fn record_runtime(&self, id: ThreadId, applied: Option<bool>, owner: Uuid) {
        let mut state = self.0.lock().unwrap();
        match applied {
            Some(enabled) => {
                state
                    .applied
                    .insert(id, SearchRuntime::Loaded { enabled, owner });
            }
            None => {
                state.applied.remove(&id);
            }
        }
    }

    fn forget_stopped(&self, id: ThreadId, owner: Uuid) {
        let mut state = self.0.lock().unwrap();
        if matches!(state.applied.get(&id), Some(SearchRuntime::Loaded { owner: current, .. }) if *current == owner)
        {
            state.applied.remove(&id);
        }
    }

    fn confirmed(&self, id: ThreadId, enabled: bool) -> bool {
        matches!(self.0.lock().unwrap().applied.get(&id), Some(SearchRuntime::Loaded { enabled: applied, .. }) if *applied == enabled)
    }

    fn begin_reload(&self, id: ThreadId) {
        self.0
            .lock()
            .unwrap()
            .applied
            .insert(id, SearchRuntime::Reloading);
    }

    fn reload_failed(&self, id: ThreadId) {
        let mut state = self.0.lock().unwrap();
        if matches!(state.applied.get(&id), Some(SearchRuntime::Reloading)) {
            state.applied.insert(id, SearchRuntime::ResumeNeeded);
        }
    }

    fn pending(&self, id: ThreadId) -> Option<bool> {
        let state = self.0.lock().unwrap();
        state
            .applied
            .get(&id)
            .filter(|value| value.needs_reload(state.preference))
            .map(|_| state.preference)
    }

    fn reserve_queue_reload(&self, id: ThreadId) -> bool {
        let mut state = self.0.lock().unwrap();
        state
            .applied
            .get(&id)
            .is_some_and(|value| value.needs_reload(state.preference))
            && state.queue_reloads.insert(id)
    }

    fn release_queue_reload(&self, id: ThreadId) {
        self.0.lock().unwrap().queue_reloads.remove(&id);
    }
}

pub(crate) struct TrackSearchRounds(pub Weak<JsonRpcState>);

impl ThreadLifecycleContributor<Config> for TrackSearchRounds {
    fn on_thread_ready<'a>(
        &'a self,
        input: ThreadReadyInput<'a, Config>,
    ) -> ExtensionFuture<'a, ()> {
        Box::pin(async move {
            if let (Some(state), Ok(id)) = (
                self.0.upgrade(),
                ThreadId::from_string(input.thread_store.level_id()),
            ) {
                let owner = Uuid::now_v7();
                input.thread_store.insert(SearchRuntimeOwner(owner));
                state
                    .deepseek_search_rounds
                    .record_runtime(id, applied(input.config), owner);
            }
        })
    }

    fn on_thread_stop<'a>(&'a self, input: ThreadStopInput<'a>) -> ExtensionFuture<'a, ()> {
        Box::pin(async move {
            if let (Some(state), Ok(id), Some(owner)) = (
                self.0.upgrade(),
                ThreadId::from_string(input.thread_store.level_id()),
                input.thread_store.get::<SearchRuntimeOwner>(),
            ) {
                // 前一个运行实例超时退出时，迟到的停止回调不能删除新的状态。
                state.deepseek_search_rounds.forget_stopped(id, owner.0);
            }
        })
    }
}

fn applied(config: &Config) -> Option<bool> {
    infinity_model_provider::connection_settings::is_deepseek_responses(
        &config.model_provider_id,
        &config.model_provider,
    )
    .then_some(config.model_provider.supports_standalone_web_search)
}

fn error(message: &str) -> JSONRPCErrorError {
    JSONRPCErrorError {
        code: INVALID_REQUEST_ERROR_CODE,
        message: message.to_owned(),
        data: None,
    }
}

pub(super) async fn admit_turn(
    state: &JsonRpcState,
    id: ThreadId,
    connection: u64,
    subscribed: bool,
) -> Result<OwnedRwLockReadGuard<()>, JSONRPCErrorError> {
    if state.deepseek_search_rounds.pending(id).is_none() {
        let permit = state
            .workspace_admission
            .try_submit(id)
            .ok_or_else(super::project_workspaces::busy_error)?;
        if state.deepseek_search_rounds.pending(id).is_none() {
            return Ok(permit);
        }
    }
    if !subscribed {
        return Err(error("请打开此会话后再应用 DeepSeek 搜索设置"));
    }
    // 与队列共用既有会话写锁；等待中的提交无法绕过配置更新。
    let edit = state.workspace_admission.edit(id).await;
    if !state.model_selections.allows_turn_start(id) {
        return Err(super::model_selection::blocked());
    }
    refresh(state, id, connection, true).await?;
    Ok(tokio::sync::OwnedRwLockWriteGuard::downgrade(edit))
}

pub(crate) fn defer_queued_turn(state: &Arc<JsonRpcState>, id: ThreadId) -> bool {
    if state.deepseek_search_rounds.pending(id).is_none() {
        return false;
    }
    let Some(connection) = state.subscribed_connection(&id.to_string()).or_else(|| {
        let native = super::UNIFFI_CONNECTION_ID;
        state.initialized(native).then_some(native)
    }) else {
        // 没有客户端承接重载的线程继续保留队列。打开会话后由队列重新尝试。
        return true;
    };
    if state.deepseek_search_rounds.reserve_queue_reload(id) {
        let state = Arc::clone(state);
        tokio::spawn(async move {
            let edit = state.workspace_admission.edit(id).await;
            let result =
                if state.model_selections.allows_turn_start(id) && state.initialized(connection) {
                    refresh(&state, id, connection, false).await
                } else {
                    Ok(false)
                };
            state.deepseek_search_rounds.release_queue_reload(id);
            drop(edit);
            match result {
                Ok(true) => {
                    if let Ok(thread) = super::model_selection::thread(&state, id).await {
                        thread
                            .emit_thread_idle_lifecycle_if_idle(ThreadIdleCause::Completed)
                            .await;
                    }
                }
                Ok(false) => {}
                Err(error) => log::warn!(
                    "DeepSeek 搜索设置未生效，保留排队消息：{id}: {}",
                    error.message
                ),
            }
        });
    }
    true
}

/// Runs with the exclusive workspace admission permit held.
async fn refresh(
    state: &JsonRpcState,
    id: ThreadId,
    connection: u64,
    manual: bool,
) -> Result<bool, JSONRPCErrorError> {
    let mut reloaded = false;
    while let Some(enabled) = state.deepseek_search_rounds.pending(id) {
        let manager = state
            .execution_thread_manager
            .get()
            .and_then(Weak::upgrade)
            .ok_or_else(|| error("线程管理器未就绪"))?;
        if let Ok(thread) = manager.get_thread(id).await {
            let status = thread.agent_status().await;
            if matches!(status, AgentStatus::Running) {
                if manual {
                    return Err(error("当前轮仍在运行，结束后将应用 DeepSeek 搜索设置"));
                }
                return Ok(false);
            }
            if !manual && matches!(status, AgentStatus::Interrupted) {
                return Ok(false);
            }
        }
        // 搜索设置不覆盖随历史恢复的模型、推理强度、权限或工作目录。
        let params = ThreadResumeParams {
            thread_id: id.to_string(),
            config: Some(deepseek_search::overrides(enabled)),
            exclude_turns: true,
            ..Default::default()
        };
        state.deepseek_search_rounds.begin_reload(id);
        let result = match state
            .upstream
            .reload_for_host(
                connection,
                params,
                codex_app_server::host_hooks::ThreadReloadMcpPolicy::Reconnect,
            )
            .await
        {
            JSONRPCMessage::Response(_) => Ok(()),
            JSONRPCMessage::Error(reply) => Err(reply.error),
            _ => Err(error("未收到 DeepSeek 搜索设置的重载结果")),
        };
        if let Err(error) = result {
            state.deepseek_search_rounds.reload_failed(id);
            return Err(error);
        }
        if !state.deepseek_search_rounds.confirmed(id, enabled) {
            state.deepseek_search_rounds.reload_failed(id);
            return Err(error("未确认 DeepSeek 搜索设置已生效"));
        }
        reloaded = true;
    }
    Ok(reloaded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saving_only_marks_loaded_deepseek_threads_for_the_next_round() {
        let rounds = SearchRounds::default();
        let same = ThreadId::new();
        let other = ThreadId::new();
        let original = Uuid::now_v7();
        rounds.record_runtime(same, Some(true), original);
        assert_eq!(rounds.pending(same), None);
        rounds.set_connection(WireApi::Responses, false);
        assert_eq!(rounds.pending(same), Some(false));
        assert_eq!(rounds.pending(other), None);
        assert!(rounds.reserve_queue_reload(same));
        assert!(!rounds.reserve_queue_reload(same));
        rounds.begin_reload(same);
        rounds.forget_stopped(same, original);
        rounds.record_runtime(same, Some(false), Uuid::now_v7());
        rounds.release_queue_reload(same);
        assert_eq!(rounds.pending(same), None);
    }

    #[test]
    fn failed_reload_keeps_the_gate_and_retry_uses_the_latest_preference() {
        let rounds = SearchRounds::default();
        let id = ThreadId::new();
        let original = Uuid::now_v7();
        rounds.record_runtime(id, Some(true), original);
        rounds.set_connection(WireApi::Responses, false);
        rounds.begin_reload(id);
        rounds.forget_stopped(id, original);
        rounds.reload_failed(id);
        assert_eq!(rounds.pending(id), Some(false));
        rounds.set_connection(WireApi::Responses, true);
        assert_eq!(rounds.pending(id), Some(true));
        rounds.record_runtime(id, Some(true), Uuid::now_v7());
        rounds.forget_stopped(id, original);
        assert!(rounds.confirmed(id, true));
        assert_eq!(rounds.pending(id), None);
    }
}

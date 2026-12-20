use super::SessionCallback;
use super::SessionConfig;
use super::SessionError;
use super::replay::ThreadEventSnapshot;
use super::replay::replay_thread_snapshot;
use crate::domain::config_policy;
use crate::domain::tool_exposure;
use anyhow::Context;
use codex_core::RolloutRecorder;
use codex_core::config::ConfigBuilder;
use codex_history::InitialHistory;
use codex_protocol::protocol::ErrorEvent;
use codex_protocol::protocol::Event;
use codex_protocol::protocol::EventMsg;
use log::debug;
use log::error;
use log::info;
use std::sync::Arc;

async fn build_codex_config(
    config: SessionConfig,
) -> Result<codex_core::config::Config, SessionError> {
    let SessionConfig {
        codex_home,
        env_vars,
        config_overrides,
        harness_overrides,
        ..
    } = config;

    let mut codex_config = ConfigBuilder::default()
        .codex_home(codex_home.clone())
        .cli_overrides(config_overrides)
        .harness_overrides(harness_overrides)
        .build()
        .await
        .with_context(|| format!("Failed to build session config at {codex_home:?}"))
        .map_err(|error| SessionError::ConfigBuild(error.to_string()))?;

    config_policy::apply(&mut codex_config);
    tool_exposure::apply(&mut codex_config);
    for (key, value) in env_vars {
        codex_config
            .permissions
            .shell_environment_policy
            .r#set
            .insert(key, value);
    }

    Ok(codex_config)
}

fn spawn_realtime_event_loop(
    tid: codex_protocol::ThreadId,
    thread: Arc<codex_core::CodexThread>,
    callback: Arc<dyn SessionCallback>,
    rt_handle: &tokio::runtime::Handle,
) {
    rt_handle.spawn(async move {
        info!("Event loop started for thread {tid}");
        loop {
            match thread.next_event().await {
                Ok(event) => {
                    callback.on_event(tid, event, false);
                }
                Err(e) => {
                    error!("Error receiving event: {e:?}. Ending loop.");
                    callback.on_event(
                        tid,
                        Event {
                            id: String::new(),
                            msg: EventMsg::Error(ErrorEvent {
                                message: format!("Stream error: {e:?}"),
                                codex_error_info: None,
                                misalignment: None,
                                rejected_audio_file_ids: Vec::new(),
                            }),
                        },
                        false,
                    );
                    break;
                }
            }
        }
        debug!("Event loop ended for thread {tid}");
    });
}

pub async fn start_session(
    thread_manager: Arc<codex_core::ThreadManager>,
    _auth_manager: Arc<codex_login::AuthManager>,
    config: SessionConfig,
    dynamic_tools: Vec<codex_protocol::dynamic_tools::DynamicToolSpec>,
    history_mode: Option<codex_protocol::protocol::ThreadHistoryMode>,
    callback: Arc<dyn SessionCallback>,
    rt_handle: tokio::runtime::Handle,
) -> Result<codex_protocol::ThreadId, SessionError> {
    // 当前不再从进程级环境变量重新加载认证，因此暂不使用 auth_manager。
    // 保留参数以维持调用接口；后续增加会话级认证时可直接接入。
    let codex_config = build_codex_config(config).await?;

    let new_thread = thread_manager
        .start_thread(codex_core::StartThreadOptions {
            dynamic_tools,
            history_mode,
            ..codex_core::StartThreadOptions::new(codex_config)
        })
        .await
        .context("Failed to start thread")
        .map_err(|e| SessionError::ThreadStart(e.to_string()))?;

    let tid = new_thread.thread_id;
    info!("Session started with ThreadId: {tid}");

    spawn_realtime_event_loop(tid, new_thread.thread, callback, &rt_handle);

    Ok(tid)
}

pub async fn resume_session(
    thread_manager: Arc<codex_core::ThreadManager>,
    auth_manager: Arc<codex_login::AuthManager>,
    config: SessionConfig,
    session_path: String,
    callback: Arc<dyn SessionCallback>,
    rt_handle: tokio::runtime::Handle,
) -> Result<codex_protocol::ThreadId, SessionError> {
    // Use absolute path provided directly
    let rollout_path = std::path::PathBuf::from(session_path);

    let initial_history = RolloutRecorder::get_rollout_history(&rollout_path)
        .await
        .with_context(|| format!("Failed to load rollout history at {rollout_path:?}"))
        .map_err(|e| SessionError::ThreadResume(e.to_string()))?;

    resume_session_from_initial_history(
        thread_manager,
        auth_manager,
        config,
        initial_history,
        callback,
        rt_handle,
    )
    .await
}

pub async fn resume_session_from_initial_history(
    thread_manager: Arc<codex_core::ThreadManager>,
    auth_manager: Arc<codex_login::AuthManager>,
    config: SessionConfig,
    initial_history: InitialHistory,
    callback: Arc<dyn SessionCallback>,
    rt_handle: tokio::runtime::Handle,
) -> Result<codex_protocol::ThreadId, SessionError> {
    let codex_config = build_codex_config(config).await?;

    resume_session_from_config(
        thread_manager,
        auth_manager,
        codex_config,
        initial_history,
        codex_protocol::mcp::ClientMcpExtensions::default(),
        callback,
        rt_handle,
    )
    .await
}

/// 使用已经解析完成的线程配置恢复会话，供需要原样保留运行时配置的生命周期操作使用。
pub async fn resume_session_from_config(
    thread_manager: Arc<codex_core::ThreadManager>,
    auth_manager: Arc<codex_login::AuthManager>,
    codex_config: codex_core::config::Config,
    initial_history: InitialHistory,
    client_mcp_extensions: codex_protocol::mcp::ClientMcpExtensions,
    callback: Arc<dyn SessionCallback>,
    rt_handle: tokio::runtime::Handle,
) -> Result<codex_protocol::ThreadId, SessionError> {
    let replay_thread_id = match &initial_history {
        InitialHistory::Resumed(resumed) => resumed.conversation_id,
        InitialHistory::New | InitialHistory::Cleared | InitialHistory::Forked(_) => {
            return Err(SessionError::ThreadResume(
                "Rollout history does not contain a resumable thread".to_string(),
            ));
        }
    };
    let snapshot = ThreadEventSnapshot::from_initial_history(&initial_history);
    let count = replay_thread_snapshot(&callback, replay_thread_id, &snapshot);
    info!("Replaying {count} items from thread {replay_thread_id} before core resume");

    let new_thread = thread_manager
        .resume_thread_with_history(
            codex_config,
            initial_history,
            auth_manager,
            None,
            client_mcp_extensions,
        )
        .await
        .with_context(|| format!("Failed to resume thread {replay_thread_id}"))
        .map_err(|e| SessionError::ThreadResume(e.to_string()))?;

    let tid = new_thread.thread_id;
    info!("Session resumed with ThreadId: {tid}");

    let session_configured_event = Event {
        id: String::new(),
        msg: EventMsg::SessionConfigured(new_thread.session_configured.clone()),
    };
    callback.on_event(tid, session_configured_event, true);

    // 启动会话的实时事件循环。
    spawn_realtime_event_loop(tid, new_thread.thread, callback, &rt_handle);

    Ok(tid)
}

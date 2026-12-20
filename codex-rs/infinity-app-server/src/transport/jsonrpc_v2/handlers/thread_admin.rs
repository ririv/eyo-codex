use crate::transport::jsonrpc_v2::INTERNAL_ERROR_CODE;
use crate::transport::jsonrpc_v2::INVALID_PARAMS_ERROR_CODE;
use crate::transport::jsonrpc_v2::JsonRpcContext;
use crate::transport::jsonrpc_v2::handlers::events::CombinedSessionCallback;
use crate::transport::jsonrpc_v2::handlers::thread::build_session_options;
use crate::transport::jsonrpc_v2::handlers::thread::build_thread_from_snapshot;
use crate::transport::jsonrpc_v2::handlers::thread::build_thread_from_stored_thread;
use crate::transport::jsonrpc_v2::handlers::thread::fetch_thread_snapshot;
use crate::transport::jsonrpc_v2::handlers::thread::resolve_work_dir;
use crate::transport::jsonrpc_v2::handlers::thread::v2_sandbox_policy_from_core;
use crate::transport::jsonrpc_v2::run_on_runtime;
use codex_app_server_protocol as v2;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_app_server_protocol::ServerNotification;
use codex_app_server_protocol::ThreadArchivedNotification;
use codex_app_server_protocol::ThreadDeletedNotification;
use codex_app_server_protocol::ThreadNameUpdatedNotification;
use codex_app_server_protocol::ThreadUnarchivedNotification;
use codex_core::CodexThread;
use codex_history::InitialHistory;
use codex_history::ResumedHistory;
use codex_protocol::ThreadId;
use codex_protocol::protocol::Op;
use codex_thread_store::ArchiveThreadParams;
use codex_thread_store::DeleteThreadParams;
use codex_thread_store::ReadThreadByRolloutPathParams;
use codex_thread_store::ReadThreadParams;
use codex_thread_store::ThreadMetadataPatch;
use codex_thread_store::ThreadStoreError;
use codex_utils_absolute_path::AbsolutePathBuf;
use log::error;
use log::info;
use log::warn;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

pub async fn handle_thread_fork(
    ctx: &JsonRpcContext,
    params: v2::ThreadForkParams,
) -> Result<v2::ThreadForkResponse, JSONRPCErrorError> {
    let source_thread_id =
        ThreadId::from_string(params.thread_id.as_str()).map_err(|err| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Invalid thread id: {err}"),
            data: None,
        })?;
    let source_thread = if let Some(path) = params.path.clone() {
        ctx.thread_store
            .read_thread_by_rollout_path(ReadThreadByRolloutPathParams {
                rollout_path: path,
                include_archived: true,
                include_history: true,
            })
            .await
            .map_err(map_thread_store_read_error)?
    } else {
        ctx.thread_store
            .read_thread(ReadThreadParams {
                thread_id: source_thread_id,
                include_archived: true,
                include_history: true,
            })
            .await
            .map_err(map_thread_store_read_error)?
    };
    let source_thread_id = source_thread.thread_id;
    let source_history = source_thread.history.ok_or_else(|| JSONRPCErrorError {
        code: INTERNAL_ERROR_CODE,
        message: format!("Thread store did not return history for thread {source_thread_id}"),
        data: None,
    })?;
    let initial_history = InitialHistory::Resumed(ResumedHistory {
        conversation_id: source_thread_id,
        history: Arc::new(source_history.items),
        history_revision: source_history.revision,
        rollout_path: source_thread.rollout_path,
    });

    let work_dir = resolve_work_dir(ctx, params.cwd.as_deref())?;
    let options = build_session_options(
        params.model,
        params.model_provider,
        params.service_tier,
        params.approval_policy,
        params.approvals_reviewer,
        params.sandbox,
        params.config,
        params.base_instructions,
        params.developer_instructions,
        None,
        None,
        None,
    )?;

    let instance = ctx.instances.primary();
    let callback = Arc::new(CombinedSessionCallback::new(
        ctx.jsonrpc_state.clone(),
        ctx.thread_manager.clone(),
        ctx.rt_handle.clone(),
        instance.turns_cache.clone(),
    ));
    let thread_manager = ctx.thread_manager.clone();
    let rt_handle = ctx.rt_handle.clone();
    let env_vars = ctx.env_vars.clone();
    let codex_home = ctx.codex_home.clone();
    let work_dir_for_fork = work_dir.clone();
    let SessionForkResult {
        thread_id,
        model,
        model_provider,
        cwd,
        approval_policy,
        approvals_reviewer,
        sandbox,
        reasoning_effort,
        service_tier,
        disabled_plugin_ids,
        thread,
    } = run_on_runtime(&ctx.rt_handle, async move {
        let cli_kv_overrides = crate::session_options::SessionOptions::parse_config_overrides(
            options.config_overrides,
        )?;
        let harness_overrides = crate::session_options::SessionOptions::resolve_harness_overrides(
            options.harness_overrides,
            &work_dir_for_fork,
        );

        let mut config = codex_core::config::ConfigBuilder::default()
            .codex_home(codex_home)
            .cli_overrides(cli_kv_overrides)
            .harness_overrides(harness_overrides)
            .build()
            .await
            .map_err(|err| err.to_string())?;
        crate::domain::config_policy::apply(&mut config);

        for (k, v) in env_vars
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
        {
            config
                .permissions
                .shell_environment_policy
                .r#set
                .insert(k.clone(), v.clone());
        }

        let fork_options = codex_core::StartThreadOptions::new(config);
        let new_thread = thread_manager
            .fork_thread_from_history(usize::MAX, fork_options, initial_history)
            .await
            .map_err(|err| err.to_string())?;

        let tid = new_thread.thread_id;
        let snapshot = fetch_thread_snapshot(thread_manager.clone(), tid).await?;
        spawn_realtime_loop(tid, new_thread.thread.clone(), callback, &rt_handle);

        let thread = build_thread_from_snapshot(
            tid,
            Some(&snapshot),
            new_thread.thread.rollout_path(),
            Some(work_dir_for_fork),
            None,
            true,
        );

        Ok::<SessionForkResult, String>(SessionForkResult {
            thread_id: tid,
            model: snapshot.model.clone(),
            model_provider: snapshot.model_provider_id.clone(),
            cwd: snapshot.cwd().clone(),
            approval_policy: v2::AskForApproval::from(snapshot.approval_policy),
            approvals_reviewer: v2::ApprovalsReviewer::from(snapshot.approvals_reviewer),
            sandbox: v2_sandbox_policy_from_core(&snapshot.sandbox_policy()),
            reasoning_effort: snapshot.reasoning_effort,
            service_tier: snapshot.service_tier,
            disabled_plugin_ids: snapshot.disabled_plugin_ids,
            thread,
        })
    })
    .await
    .map_err(|err| JSONRPCErrorError {
        code: INTERNAL_ERROR_CODE,
        message: err,
        data: None,
    })?;

    ctx.jsonrpc_state
        .set_thread_raw_events_enabled(&thread_id.to_string(), false);
    Ok(v2::ThreadForkResponse {
        thread,
        model,
        model_provider,
        service_tier,
        disabled_plugin_ids,
        cwd,
        instruction_sources: Vec::new(),
        approval_policy,
        approvals_reviewer,
        sandbox,
        runtime_workspace_roots: Vec::new(),
        active_permission_profile: None,
        reasoning_effort,
        multi_agent_mode: codex_protocol::config_types::MultiAgentMode::ExplicitRequestOnly,
    })
}

pub async fn handle_thread_archive(
    ctx: &JsonRpcContext,
    params: v2::ThreadArchiveParams,
) -> Result<v2::ThreadArchiveResponse, JSONRPCErrorError> {
    let thread_id =
        ThreadId::from_string(params.thread_id.as_str()).map_err(|err| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Invalid thread id: {err}"),
            data: None,
        })?;
    prepare_thread_for_removal(ctx, thread_id, "archive").await;
    ctx.thread_store
        .archive_thread(ArchiveThreadParams { thread_id })
        .await
        .map_err(|err| map_thread_store_archive_error("archive", err))?;
    ctx.jsonrpc_state
        .send_notification(ServerNotification::ThreadArchived(
            ThreadArchivedNotification {
                thread_id: params.thread_id,
            },
        ));
    Ok(v2::ThreadArchiveResponse {})
}

pub async fn handle_thread_delete(
    ctx: &JsonRpcContext,
    params: v2::ThreadDeleteParams,
) -> Result<v2::ThreadDeleteResponse, JSONRPCErrorError> {
    let thread_id =
        ThreadId::from_string(params.thread_id.as_str()).map_err(|err| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Invalid thread id: {err}"),
            data: None,
        })?;

    let thread_ids = thread_delete_targets(ctx, thread_id).await?;
    validate_root_thread_delete(ctx, thread_id, thread_ids.len() > 1).await?;

    for thread_id_to_delete in thread_ids.iter().copied() {
        prepare_thread_for_removal(ctx, thread_id_to_delete, "delete").await;
    }

    // 子线程先删，根线程最后删。这样任意一步失败时，SQLite 里的 spawn 边仍可用于重试。
    let mut delete_order = thread_ids.iter().skip(1).rev().copied().collect::<Vec<_>>();
    delete_order.push(thread_id);
    for thread_id_to_delete in delete_order.iter().copied() {
        match ctx
            .thread_store
            .delete_thread(DeleteThreadParams {
                thread_id: thread_id_to_delete,
            })
            .await
        {
            Ok(()) => {}
            Err(ThreadStoreError::ThreadNotFound { .. }) => {}
            Err(err) => return Err(map_thread_store_delete_error(err)),
        }
    }

    if let Some(state_db) = ctx.state_db.as_ref() {
        state_db
            .delete_threads_strict(thread_ids.as_slice())
            .await
            .map_err(|err| JSONRPCErrorError {
                code: INTERNAL_ERROR_CODE,
                message: format!("Failed to delete thread state for {thread_id}: {err}"),
                data: None,
            })?;
    }

    for thread_id_to_delete in delete_order {
        let thread_id_to_delete = thread_id_to_delete.to_string();
        ctx.jsonrpc_state
            .send_notification(ServerNotification::ThreadDeleted(
                ThreadDeletedNotification {
                    thread_id: thread_id_to_delete,
                },
            ));
    }

    Ok(v2::ThreadDeleteResponse {})
}

pub async fn handle_thread_unarchive(
    ctx: &JsonRpcContext,
    params: v2::ThreadUnarchiveParams,
) -> Result<v2::ThreadUnarchiveResponse, JSONRPCErrorError> {
    let thread_id =
        ThreadId::from_string(params.thread_id.as_str()).map_err(|err| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Invalid thread id: {err}"),
            data: None,
        })?;
    let stored_thread = ctx
        .thread_store
        .unarchive_thread(ArchiveThreadParams { thread_id })
        .await
        .map_err(|err| map_thread_store_archive_error("unarchive", err))?;
    let thread = build_thread_from_stored_thread(&stored_thread, false);
    ctx.jsonrpc_state
        .send_notification(ServerNotification::ThreadUnarchived(
            ThreadUnarchivedNotification {
                thread_id: params.thread_id,
            },
        ));
    Ok(v2::ThreadUnarchiveResponse { thread })
}

async fn thread_delete_targets(
    ctx: &JsonRpcContext,
    thread_id: ThreadId,
) -> Result<Vec<ThreadId>, JSONRPCErrorError> {
    let mut thread_ids = state_db_spawn_subtree_thread_ids(ctx, thread_id).await?;
    let mut seen = thread_ids.iter().copied().collect::<HashSet<_>>();

    match ctx
        .thread_manager
        .list_agent_subtree_thread_ids(thread_id)
        .await
    {
        Ok(live_thread_ids) => {
            for live_thread_id in live_thread_ids {
                if seen.insert(live_thread_id) {
                    thread_ids.push(live_thread_id);
                }
            }
        }
        Err(err) => {
            return Err(JSONRPCErrorError {
                code: INTERNAL_ERROR_CODE,
                message: format!("Failed to list live spawned threads for {thread_id}: {err}"),
                data: None,
            });
        }
    }

    Ok(thread_ids)
}

async fn state_db_spawn_subtree_thread_ids(
    ctx: &JsonRpcContext,
    thread_id: ThreadId,
) -> Result<Vec<ThreadId>, JSONRPCErrorError> {
    let mut thread_ids = vec![thread_id];
    let Some(state_db) = ctx.state_db.as_ref() else {
        return Ok(thread_ids);
    };
    let mut seen = HashSet::from([thread_id]);
    let descendants = state_db
        .list_thread_spawn_descendants(thread_id)
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("Failed to list spawned descendants for {thread_id}: {err}"),
            data: None,
        })?;
    for descendant_id in descendants {
        if seen.insert(descendant_id) {
            thread_ids.push(descendant_id);
        }
    }
    Ok(thread_ids)
}

async fn validate_root_thread_delete(
    ctx: &JsonRpcContext,
    thread_id: ThreadId,
    has_descendants: bool,
) -> Result<(), JSONRPCErrorError> {
    if let Ok(thread) = ctx.thread_manager.get_thread(thread_id).await {
        if !thread.config_snapshot().await.ephemeral {
            return Ok(());
        }
        return Err(JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Thread is not persisted and cannot be deleted: {thread_id}"),
            data: None,
        });
    }

    match ctx
        .thread_store
        .read_thread(ReadThreadParams {
            thread_id,
            include_archived: true,
            include_history: false,
        })
        .await
    {
        Ok(_) => Ok(()),
        Err(ThreadStoreError::ThreadNotFound { .. }) => {
            if has_descendants {
                return Ok(());
            }
            let Some(state_db) = ctx.state_db.as_ref() else {
                return Err(map_thread_store_delete_error(
                    ThreadStoreError::ThreadNotFound { thread_id },
                ));
            };
            if state_db
                .get_thread(thread_id)
                .await
                .map_err(|err| JSONRPCErrorError {
                    code: INTERNAL_ERROR_CODE,
                    message: format!("Failed to read thread state for {thread_id}: {err}"),
                    data: None,
                })?
                .is_some()
            {
                Ok(())
            } else {
                Err(map_thread_store_delete_error(
                    ThreadStoreError::ThreadNotFound { thread_id },
                ))
            }
        }
        Err(err) => Err(map_thread_store_delete_error(err)),
    }
}

enum ThreadRemovalShutdownResult {
    Complete,
    SubmitFailed,
    TimedOut,
}

// 对齐 app-server 的删除/归档前卸载语义：先让 live thread 退出，再清理 app-host 自己的运行时状态。
async fn prepare_thread_for_removal(ctx: &JsonRpcContext, thread_id: ThreadId, operation: &str) {
    let removed_thread = ctx.thread_manager.remove_thread(&thread_id).await;
    if let Some(thread) = removed_thread {
        info!("thread {thread_id} was active; shutting down");
        match wait_for_thread_shutdown(&thread).await {
            ThreadRemovalShutdownResult::Complete => {}
            ThreadRemovalShutdownResult::SubmitFailed => {
                error!(
                    "failed to submit Shutdown to thread {thread_id}; proceeding with {operation}"
                );
            }
            ThreadRemovalShutdownResult::TimedOut => {
                warn!("thread {thread_id} shutdown timed out; proceeding with {operation}");
            }
        }
    }
    finalize_thread_teardown(ctx, thread_id);
}

async fn wait_for_thread_shutdown(thread: &Arc<CodexThread>) -> ThreadRemovalShutdownResult {
    match tokio::time::timeout(Duration::from_secs(10), thread.shutdown_and_wait()).await {
        Ok(Ok(())) => ThreadRemovalShutdownResult::Complete,
        Ok(Err(_)) => ThreadRemovalShutdownResult::SubmitFailed,
        Err(_) => ThreadRemovalShutdownResult::TimedOut,
    }
}

fn finalize_thread_teardown(ctx: &JsonRpcContext, thread_id: ThreadId) {
    let thread_id = thread_id.to_string();
    ctx.jsonrpc_state
        .remove_thread_runtime_state(thread_id.as_str());
    ctx.instances
        .primary()
        .turns_cache
        .remove(thread_id.as_str());
}

pub async fn handle_thread_set_name(
    ctx: &JsonRpcContext,
    params: v2::ThreadSetNameParams,
) -> Result<v2::ThreadSetNameResponse, JSONRPCErrorError> {
    let thread_name = params.name.clone();
    let thread_id =
        ThreadId::from_string(params.thread_id.as_str()).map_err(|err| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Invalid thread id: {err}"),
            data: None,
        })?;
    ctx.thread_manager
        .update_thread_metadata(
            thread_id,
            ThreadMetadataPatch {
                name: Some(Some(params.name)),
                ..Default::default()
            },
            false,
        )
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: err.to_string(),
            data: None,
        })?;
    ctx.jsonrpc_state
        .send_notification(ServerNotification::ThreadNameUpdated(
            ThreadNameUpdatedNotification {
                thread_id: params.thread_id,
                thread_name: Some(thread_name),
            },
        ));
    Ok(v2::ThreadSetNameResponse {})
}

pub async fn handle_thread_compact_start(
    ctx: &JsonRpcContext,
    params: v2::ThreadCompactStartParams,
) -> Result<v2::ThreadCompactStartResponse, JSONRPCErrorError> {
    let thread_id =
        ThreadId::from_string(params.thread_id.as_str()).map_err(|err| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Invalid thread id: {err}"),
            data: None,
        })?;
    let thread = ctx
        .thread_manager
        .get_thread(thread_id)
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: err.to_string(),
            data: None,
        })?;
    thread
        .submit(Op::Compact)
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: err.to_string(),
            data: None,
        })?;
    Ok(v2::ThreadCompactStartResponse {})
}

pub async fn handle_thread_background_terminals_clean(
    ctx: &JsonRpcContext,
    params: v2::ThreadBackgroundTerminalsCleanParams,
) -> Result<v2::ThreadBackgroundTerminalsCleanResponse, JSONRPCErrorError> {
    let thread_id =
        ThreadId::from_string(params.thread_id.as_str()).map_err(|err| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Invalid thread id: {err}"),
            data: None,
        })?;
    let thread = ctx
        .thread_manager
        .get_thread(thread_id)
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: err.to_string(),
            data: None,
        })?;
    thread
        .submit(Op::CleanBackgroundTerminals)
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: err.to_string(),
            data: None,
        })?;
    Ok(v2::ThreadBackgroundTerminalsCleanResponse {})
}

#[derive(Debug)]
struct SessionForkResult {
    thread_id: ThreadId,
    thread: v2::Thread,
    model: String,
    model_provider: String,
    cwd: AbsolutePathBuf,
    approval_policy: v2::AskForApproval,
    approvals_reviewer: v2::ApprovalsReviewer,
    sandbox: v2::SandboxPolicy,
    reasoning_effort: Option<codex_protocol::openai_models::ReasoningEffort>,
    service_tier: Option<String>,
    disabled_plugin_ids: Vec<String>,
}

fn map_thread_store_archive_error(action: &str, err: ThreadStoreError) -> JSONRPCErrorError {
    match err {
        ThreadStoreError::InvalidRequest { message } => JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message,
            data: None,
        },
        ThreadStoreError::ThreadNotFound { thread_id } => JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Thread not found: {thread_id}"),
            data: None,
        },
        ThreadStoreError::Unsupported { operation } => JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("{operation} is not supported"),
            data: None,
        },
        err => JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("Failed to {action} thread: {err}"),
            data: None,
        },
    }
}

fn map_thread_store_delete_error(err: ThreadStoreError) -> JSONRPCErrorError {
    match err {
        ThreadStoreError::InvalidRequest { message } => JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message,
            data: None,
        },
        ThreadStoreError::ThreadNotFound { thread_id } => JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Thread not found: {thread_id}"),
            data: None,
        },
        ThreadStoreError::Unsupported { operation } => JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("{operation} is not supported"),
            data: None,
        },
        err => JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("Failed to delete thread: {err}"),
            data: None,
        },
    }
}

fn map_thread_store_read_error(err: ThreadStoreError) -> JSONRPCErrorError {
    match err {
        ThreadStoreError::InvalidRequest { message } => JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message,
            data: None,
        },
        ThreadStoreError::ThreadNotFound { thread_id } => JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Thread not found: {thread_id}"),
            data: None,
        },
        ThreadStoreError::Unsupported { operation } => JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("{operation} is not supported"),
            data: None,
        },
        err => JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("Failed to read thread: {err}"),
            data: None,
        },
    }
}

fn spawn_realtime_loop(
    tid: ThreadId,
    thread: Arc<codex_core::CodexThread>,
    callback: Arc<dyn crate::domain::session::SessionCallback>,
    rt_handle: &tokio::runtime::Handle,
) {
    rt_handle.spawn(async move {
        while let Ok(event) = thread.next_event().await {
            callback.on_event(tid, event, false);
        }
    });
}

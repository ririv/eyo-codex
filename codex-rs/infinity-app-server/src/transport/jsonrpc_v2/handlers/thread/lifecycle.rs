use super::mapping::build_thread_from_snapshot;
use super::mapping::build_thread_from_stored_thread;
use super::mapping::set_thread_name_from_title;
use super::mapping::thread_title_for_context;
use super::mapping::v2_sandbox_policy_from_core;
use super::options::build_session_options;
use super::options::fetch_thread_snapshot;
use super::options::resolve_work_dir;
use crate::transport::jsonrpc_v2::INTERNAL_ERROR_CODE;
use crate::transport::jsonrpc_v2::INVALID_PARAMS_ERROR_CODE;
use crate::transport::jsonrpc_v2::JsonRpcContext;
use crate::transport::jsonrpc_v2::handlers::events::CombinedSessionCallback;
use crate::transport::jsonrpc_v2::run_on_runtime;
use codex_app_server_protocol as v2;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_app_server_protocol::ServerNotification;
use codex_app_server_protocol::ThreadRevertedNotification;
use codex_history::InitialHistory;
use codex_history::ResumedHistory;
use codex_history::RolloutItem;
use codex_protocol::ThreadId;
use codex_protocol::protocol::AgentStatus;
use codex_protocol::protocol::ThreadHistoryMode;
use codex_thread_store::LoadThreadHistoryParams;
use codex_thread_store::ReadThreadByRolloutPathParams;
use codex_thread_store::ReadThreadParams;
use codex_thread_store::ThreadStoreError;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThreadReloadPreparation {
    RejectRunning,
    Shutdown,
    AlreadyStopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResumeHistoryCompatibility {
    SameProvider,
    CrossProvider,
}

impl ResumeHistoryCompatibility {
    fn from_providers(source_provider: &str, target_provider: Option<&str>) -> Self {
        match target_provider {
            Some(target_provider) if target_provider != source_provider => Self::CrossProvider,
            Some(_) | None => Self::SameProvider,
        }
    }
}

fn is_provider_bound_response_item(item: &codex_protocol::models::ResponseItem) -> bool {
    matches!(
        item,
        codex_protocol::models::ResponseItem::Reasoning { .. }
            | codex_protocol::models::ResponseItem::Compaction { .. }
            | codex_protocol::models::ResponseItem::ContextCompaction { .. }
    )
}

fn prepare_cross_provider_response_item(
    mut response: codex_history::ResponseItemEnvelope,
) -> Option<codex_history::ResponseItemEnvelope> {
    if is_provider_bound_response_item(&response.item) {
        return None;
    }

    // 输出 ID 由生成它的提供商定义。跨提供商重放时保留消息和工具调用的语义内容，
    // 仅清除不可移植的服务端标识；call_id 仍负责连接工具调用与工具结果。
    response.item.set_id(None);
    Some(response)
}

/// 跨提供商时只清理新运行实例使用的模型上下文，不修改磁盘中的完整会话历史。
fn prepare_resume_history(
    history: Vec<RolloutItem>,
    compatibility: ResumeHistoryCompatibility,
) -> Vec<RolloutItem> {
    if compatibility == ResumeHistoryCompatibility::SameProvider {
        return history;
    }

    history
        .into_iter()
        .filter_map(|item| match item {
            RolloutItem::ResponseItem(response) => {
                prepare_cross_provider_response_item(response).map(RolloutItem::ResponseItem)
            }
            RolloutItem::Compacted(mut compacted) => {
                if let Some(replacement_history) = compacted.replacement_history.as_mut() {
                    *replacement_history = std::mem::take(replacement_history)
                        .into_iter()
                        .filter_map(prepare_cross_provider_response_item)
                        .collect();
                }
                Some(RolloutItem::Compacted(compacted))
            }
            item => Some(item),
        })
        .collect()
}

fn thread_reload_preparation(status: &AgentStatus) -> ThreadReloadPreparation {
    match status {
        AgentStatus::PendingInit | AgentStatus::Running => ThreadReloadPreparation::RejectRunning,
        AgentStatus::Interrupted | AgentStatus::Completed(_) | AgentStatus::Errored(_) => {
            ThreadReloadPreparation::Shutdown
        }
        AgentStatus::Shutdown | AgentStatus::NotFound => ThreadReloadPreparation::AlreadyStopped,
    }
}

pub async fn handle_thread_start(
    ctx: &JsonRpcContext,
    params: v2::ThreadStartParams,
) -> Result<v2::ThreadStartResponse, JSONRPCErrorError> {
    super::validation::validate_start_params(&params)?;
    let experimental_raw_events = params.experimental_raw_events;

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
        params.ephemeral,
        params.dynamic_tools,
        params.history_mode,
    )?;
    let instance = ctx.instances.primary();
    let runtime = crate::instance::runtime::InstanceRuntime::from_parts(
        ctx.thread_manager.clone(),
        ctx.auth_manager.clone(),
        ctx.rt_handle.clone(),
        ctx.env_vars.clone(),
        ctx.codex_home.clone(),
        instance.clone(),
    );
    let callback = Arc::new(CombinedSessionCallback::new(
        ctx.jsonrpc_state.clone(),
        ctx.thread_manager.clone(),
        ctx.rt_handle.clone(),
        instance.turns_cache.clone(),
    ));

    let work_dir_for_start = work_dir.clone();
    let thread_id = run_on_runtime(&ctx.rt_handle, async move {
        runtime
            .start_session(work_dir_for_start, options, callback)
            .await
    })
    .await
    .map_err(|err| JSONRPCErrorError {
        code: INTERNAL_ERROR_CODE,
        message: err,
        data: None,
    })?;

    let thread_manager = ctx.thread_manager.clone();
    let thread_id_for_snapshot = thread_id;
    let snapshot = run_on_runtime(&ctx.rt_handle, async move {
        fetch_thread_snapshot(thread_manager, thread_id_for_snapshot).await
    })
    .await
    .map_err(|message| JSONRPCErrorError {
        code: INTERNAL_ERROR_CODE,
        message,
        data: None,
    })?;

    let thread = build_thread_from_snapshot(
        thread_id,
        Some(&snapshot),
        None,
        Some(work_dir.clone()),
        None,
        true,
    );

    ctx.jsonrpc_state
        .set_thread_raw_events_enabled(&thread_id.to_string(), false);
    ctx.jsonrpc_state
        .set_thread_raw_events_enabled(&thread_id.to_string(), experimental_raw_events);

    Ok(v2::ThreadStartResponse {
        thread,
        model: snapshot.model.clone(),
        model_provider: snapshot.model_provider_id.clone(),
        service_tier: snapshot.service_tier.clone(),
        disabled_plugin_ids: snapshot.disabled_plugin_ids.clone(),
        cwd: snapshot.cwd().clone(),
        instruction_sources: Vec::new(),
        approval_policy: v2::AskForApproval::from(snapshot.approval_policy),
        approvals_reviewer: v2::ApprovalsReviewer::from(snapshot.approvals_reviewer),
        sandbox: v2_sandbox_policy_from_core(&snapshot.sandbox_policy()),
        runtime_workspace_roots: snapshot.workspace_roots.clone(),
        active_permission_profile: snapshot.active_permission_profile.clone().map(Into::into),
        reasoning_effort: snapshot.reasoning_effort,
        multi_agent_mode: codex_protocol::config_types::MultiAgentMode::ExplicitRequestOnly,
    })
}

pub async fn handle_thread_resume(
    ctx: &JsonRpcContext,
    params: v2::ThreadResumeParams,
) -> Result<v2::ThreadResumeResponse, JSONRPCErrorError> {
    handle_thread_resume_with_source_provider(ctx, params, None).await
}

/// 将分页线程持久化历史替换为指定 turn 之前的前缀，并保持逻辑 thread id 不变。
pub async fn handle_thread_revert(
    ctx: &JsonRpcContext,
    params: v2::ThreadRevertParams,
) -> Result<v2::ThreadRevertResponse, JSONRPCErrorError> {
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
            code: INVALID_PARAMS_ERROR_CODE,
            message: err.to_string(),
            data: None,
        })?;
    let snapshot = thread.config_snapshot().await;
    if snapshot.history_mode != ThreadHistoryMode::Paginated {
        return Err(JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: "thread/revert only supports paginated threads".to_string(),
            data: None,
        });
    }

    let config = thread.config().await.as_ref().clone();
    let settings = thread.restorable_thread_settings().await;
    let client_mcp_extensions = thread.client_mcp_extensions();
    tokio::time::timeout(Duration::from_secs(10), thread.shutdown_and_wait())
        .await
        .map_err(|_| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("Timed out shutting down thread {thread_id} before revert"),
            data: None,
        })?
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("Failed to shut down thread {thread_id} before revert: {err}"),
            data: None,
        })?;
    if ctx
        .thread_manager
        .remove_thread_if_matches(&thread_id, &thread)
        .await
        .is_none()
    {
        return Err(JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("Thread {thread_id} changed while it was being reverted"),
            data: None,
        });
    }

    ctx.jsonrpc_state
        .remove_thread_runtime_state(params.thread_id.as_str());
    ctx.instances
        .primary()
        .turns_cache
        .remove(params.thread_id.as_str());
    let revert_result = ctx
        .thread_store
        .revert_thread(codex_thread_store::RevertThreadParams {
            thread_id,
            before_turn_id: params.before_turn_id,
            multi_agent_version: thread.multi_agent_version(),
        })
        .await
        .map_err(map_thread_store_read_error);

    let stored_thread = read_stored_thread_for_resume(ctx, thread_id, None, false).await?;
    let rollout_path = stored_thread.rollout_path.clone();
    let history = ctx
        .thread_store
        .load_latest_model_context(LoadThreadHistoryParams {
            thread_id,
            include_archived: true,
        })
        .await
        .map_err(map_thread_store_read_error)?;
    let initial_history = InitialHistory::Resumed(ResumedHistory {
        conversation_id: thread_id,
        history: Arc::new(history.items),
        history_revision: history.revision,
        rollout_path: rollout_path.clone(),
    });
    let instance = ctx.instances.primary();
    let runtime = crate::instance::runtime::InstanceRuntime::from_parts(
        ctx.thread_manager.clone(),
        ctx.auth_manager.clone(),
        ctx.rt_handle.clone(),
        ctx.env_vars.clone(),
        ctx.codex_home.clone(),
        instance.clone(),
    );
    let callback = Arc::new(CombinedSessionCallback::new(
        ctx.jsonrpc_state.clone(),
        ctx.thread_manager.clone(),
        ctx.rt_handle.clone(),
        instance.turns_cache.clone(),
    ));
    let resumed_thread_id = runtime
        .resume_session_from_config(config, initial_history, client_mcp_extensions, callback)
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("Failed to reload thread {thread_id} after revert: {err}"),
            data: None,
        })?;
    if resumed_thread_id != thread_id {
        return Err(JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("Thread {thread_id} reloaded as {resumed_thread_id} after revert"),
            data: None,
        });
    }
    let resumed_thread = ctx
        .thread_manager
        .get_thread(thread_id)
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: err.to_string(),
            data: None,
        })?;
    resumed_thread
        .restore_thread_settings(settings)
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("Failed to restore thread {thread_id} settings after revert: {err}"),
            data: None,
        })?;

    let refreshed_snapshot = resumed_thread.config_snapshot().await;
    let mut response_thread = build_thread_from_snapshot(
        thread_id,
        Some(&refreshed_snapshot),
        rollout_path,
        Some(refreshed_snapshot.cwd().as_path().to_path_buf()),
        None,
        false,
    );
    if let Some(title) = thread_title_for_context(ctx, thread_id).await {
        set_thread_name_from_title(&mut response_thread, title);
    }

    let cursor_page = super::history::handle_thread_turns_list(
        ctx,
        v2::ThreadTurnsListParams {
            thread_id: params.thread_id.clone(),
            cursor: None,
            limit: Some(1),
            sort_direction: Some(v2::SortDirection::Desc),
            items_view: Some(v2::TurnItemsView::NotLoaded),
        },
    )
    .await?;
    revert_result?;
    ctx.jsonrpc_state
        .send_notification(ServerNotification::ThreadReverted(
            ThreadRevertedNotification {
                thread_id: params.thread_id,
            },
        ));
    Ok(v2::ThreadRevertResponse {
        thread: response_thread,
        turns_backwards_cursor: cursor_page.backwards_cursor,
        items_backwards_cursor: None,
    })
}

async fn handle_thread_resume_with_source_provider(
    ctx: &JsonRpcContext,
    params: v2::ThreadResumeParams,
    source_provider_override: Option<String>,
) -> Result<v2::ThreadResumeResponse, JSONRPCErrorError> {
    if params.history.is_some() {
        return Err(JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: "history resume not supported on mobile".to_string(),
            data: None,
        });
    }

    let resume_thread_id =
        ThreadId::from_string(params.thread_id.as_str()).map_err(|err| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Invalid thread id: {err}"),
            data: None,
        })?;
    let mut stored_thread = read_stored_thread_for_resume(
        ctx,
        resume_thread_id,
        params.path.clone(),
        /*include_history*/ false,
    )
    .await?;
    let history_compatibility = ResumeHistoryCompatibility::from_providers(
        source_provider_override
            .as_deref()
            .unwrap_or(stored_thread.model_provider.as_str()),
        params.model_provider.as_deref(),
    );
    let stored_thread_id = stored_thread.thread_id;
    let rollout_path = stored_thread.rollout_path.clone();
    let (stored_history, history_revision) =
        if stored_thread.history_mode == ThreadHistoryMode::Paginated {
            let history = ctx
                .thread_store
                .load_latest_model_context(LoadThreadHistoryParams {
                    thread_id: stored_thread_id,
                    include_archived: true,
                })
                .await
                .map_err(map_thread_store_read_error)?;
            (history.items, history.revision)
        } else {
            stored_thread = read_stored_thread_for_resume(
                ctx,
                resume_thread_id,
                params.path.clone(),
                /*include_history*/ true,
            )
            .await?;
            let history = stored_thread
                .history
                .take()
                .ok_or_else(|| JSONRPCErrorError {
                    code: INTERNAL_ERROR_CODE,
                    message: format!(
                        "Thread store did not return history for thread {stored_thread_id}"
                    ),
                    data: None,
                })?;
            (history.items, history.revision)
        };
    let stored_history = prepare_resume_history(stored_history, history_compatibility);
    let initial_history = InitialHistory::Resumed(ResumedHistory {
        conversation_id: stored_thread_id,
        history: Arc::new(stored_history),
        // 跨提供商整理改变了历史内容，不能再携带原快照的修订标识。
        history_revision: match history_compatibility {
            ResumeHistoryCompatibility::SameProvider => history_revision,
            ResumeHistoryCompatibility::CrossProvider => None,
        },
        rollout_path: rollout_path.clone(),
    });

    let requested_work_dir = params
        .cwd
        .as_deref()
        .map(|cwd| resolve_work_dir(ctx, Some(cwd)))
        .transpose()?;
    let work_dir = resume_work_dir_from_values(requested_work_dir, stored_thread.cwd.clone());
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
    let runtime = crate::instance::runtime::InstanceRuntime::from_parts(
        ctx.thread_manager.clone(),
        ctx.auth_manager.clone(),
        ctx.rt_handle.clone(),
        ctx.env_vars.clone(),
        ctx.codex_home.clone(),
        instance.clone(),
    );
    let callback = Arc::new(CombinedSessionCallback::new(
        ctx.jsonrpc_state.clone(),
        ctx.thread_manager.clone(),
        ctx.rt_handle.clone(),
        instance.turns_cache.clone(),
    ));

    let work_dir_for_resume = work_dir.clone();
    let thread_id = run_on_runtime(&ctx.rt_handle, async move {
        runtime
            .resume_session_from_initial_history(
                initial_history,
                work_dir_for_resume,
                options,
                callback,
            )
            .await
    })
    .await
    .map_err(|err| JSONRPCErrorError {
        code: INTERNAL_ERROR_CODE,
        message: err,
        data: None,
    })?;

    let thread_manager = ctx.thread_manager.clone();
    let thread_id_for_snapshot = thread_id;
    let snapshot = run_on_runtime(&ctx.rt_handle, async move {
        fetch_thread_snapshot(thread_manager, thread_id_for_snapshot).await
    })
    .await
    .map_err(|message| JSONRPCErrorError {
        code: INTERNAL_ERROR_CODE,
        message,
        data: None,
    })?;

    // 预览、名称和时间等持久化元数据以线程存储为准；快照只覆盖恢复后才确定的运行时配置。
    let runtime_thread = build_thread_from_snapshot(
        thread_id,
        Some(&snapshot),
        rollout_path,
        Some(work_dir.clone()),
        None,
        true,
    );
    let mut thread = build_thread_from_stored_thread(&stored_thread, true);
    thread.environments = runtime_thread.environments;
    thread.ephemeral = runtime_thread.ephemeral;
    thread.history_mode = runtime_thread.history_mode;
    thread.model_provider = runtime_thread.model_provider;
    thread.model = runtime_thread.model;
    thread.reasoning_effort = runtime_thread.reasoning_effort;
    thread.path = runtime_thread.path;
    thread.cwd = runtime_thread.cwd;
    if let Some(title) = thread_title_for_context(ctx, thread_id).await {
        set_thread_name_from_title(&mut thread, title);
    }

    thread.status = super::runtime_status::read_runtime_status(ctx, thread_id).await;
    Ok(v2::ThreadResumeResponse {
        thread,
        model: snapshot.model.clone(),
        model_provider: snapshot.model_provider_id.clone(),
        service_tier: snapshot.service_tier.clone(),
        disabled_plugin_ids: snapshot.disabled_plugin_ids.clone(),
        cwd: snapshot.cwd().clone(),
        instruction_sources: Vec::new(),
        approval_policy: v2::AskForApproval::from(snapshot.approval_policy),
        approvals_reviewer: v2::ApprovalsReviewer::from(snapshot.approvals_reviewer),
        sandbox: v2_sandbox_policy_from_core(&snapshot.sandbox_policy()),
        runtime_workspace_roots: snapshot.workspace_roots.clone(),
        active_permission_profile: snapshot.active_permission_profile.clone().map(Into::into),
        reasoning_effort: snapshot.reasoning_effort,
        collaboration_mode: Some(snapshot.collaboration_mode.clone()),
        multi_agent_mode: codex_protocol::config_types::MultiAgentMode::ExplicitRequestOnly,
        initial_turns_page: None,
        turns_backwards_cursor: None,
        items_backwards_cursor: None,
    })
}

/// 关闭当前空闲运行实例，并使用相同线程与显式模型配置重新加载。
///
/// 模型提供商等配置绑定在 Core 的会话运行实例上，不能只改配置文件。这里保留持久化历史和
/// thread id，只替换运行实例；进行中的线程会被明确拒绝，避免模型切换意外中断任务。
pub async fn handle_thread_reload(
    ctx: &JsonRpcContext,
    params: v2::ThreadResumeParams,
) -> Result<v2::ThreadResumeResponse, JSONRPCErrorError> {
    if params.model.is_none() || params.model_provider.is_none() {
        return Err(JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: "thread reload requires explicit model and modelProvider".to_string(),
            data: None,
        });
    }

    let thread_id =
        ThreadId::from_string(params.thread_id.as_str()).map_err(|err| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Invalid thread id: {err}"),
            data: None,
        })?;

    let mut source_provider = None;
    if let Ok(thread) = ctx.thread_manager.get_thread(thread_id).await {
        source_provider = Some(thread.config_snapshot().await.model_provider_id);
        match thread_reload_preparation(&thread.agent_status().await) {
            ThreadReloadPreparation::RejectRunning => {
                return Err(JSONRPCErrorError {
                    code: INVALID_PARAMS_ERROR_CODE,
                    message: format!(
                        "Thread {thread_id} is running and cannot change model configuration"
                    ),
                    data: None,
                });
            }
            ThreadReloadPreparation::Shutdown => {
                match tokio::time::timeout(Duration::from_secs(10), thread.shutdown_and_wait())
                    .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => {
                        return Err(JSONRPCErrorError {
                            code: INTERNAL_ERROR_CODE,
                            message: format!("Failed to shut down thread {thread_id}: {err}"),
                            data: None,
                        });
                    }
                    Err(_) => {
                        return Err(JSONRPCErrorError {
                            code: INTERNAL_ERROR_CODE,
                            message: format!("Timed out shutting down thread {thread_id}"),
                            data: None,
                        });
                    }
                }
            }
            ThreadReloadPreparation::AlreadyStopped => {}
        }

        if ctx
            .thread_manager
            .remove_thread_if_matches(&thread_id, &thread)
            .await
            .is_none()
        {
            return Err(JSONRPCErrorError {
                code: INTERNAL_ERROR_CODE,
                message: format!("Thread {thread_id} changed while it was being reloaded"),
                data: None,
            });
        }

        let thread_id_string = thread_id.to_string();
        ctx.jsonrpc_state
            .remove_thread_runtime_state(thread_id_string.as_str());
        ctx.instances
            .primary()
            .turns_cache
            .remove(thread_id_string.as_str());
    }

    handle_thread_resume_with_source_provider(ctx, params, source_provider).await
}

async fn read_stored_thread_for_resume(
    ctx: &JsonRpcContext,
    thread_id: ThreadId,
    rollout_path: Option<std::path::PathBuf>,
    include_history: bool,
) -> Result<codex_thread_store::StoredThread, JSONRPCErrorError> {
    if let Some(rollout_path) = rollout_path {
        ctx.thread_store
            .read_thread_by_rollout_path(ReadThreadByRolloutPathParams {
                rollout_path,
                include_archived: true,
                include_history,
            })
            .await
            .map_err(map_thread_store_read_error)
    } else {
        ctx.thread_store
            .read_thread(ReadThreadParams {
                thread_id,
                include_archived: true,
                include_history,
            })
            .await
            .map_err(map_thread_store_read_error)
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

fn resume_work_dir_from_values(
    requested_work_dir: Option<std::path::PathBuf>,
    stored_cwd: std::path::PathBuf,
) -> std::path::PathBuf {
    requested_work_dir.unwrap_or(stored_cwd)
}

#[cfg(test)]
mod tests {
    use super::ResumeHistoryCompatibility;
    use super::ThreadReloadPreparation;
    use super::prepare_resume_history;
    use super::resume_work_dir_from_values;
    use super::thread_reload_preparation;
    use codex_history::CompactedItem;
    use codex_history::ResponseItemEnvelope;
    use codex_history::RolloutItem;
    use codex_protocol::ResponseItemId;
    use codex_protocol::models::ContentItem;
    use codex_protocol::models::ReasoningItemContent;
    use codex_protocol::models::ResponseItem;
    use codex_protocol::protocol::AgentStatus;
    use std::path::PathBuf;

    #[test]
    fn resume_without_requested_cwd_uses_stored_thread_cwd() {
        let stored_cwd = PathBuf::from("/workspace/project");

        let work_dir = resume_work_dir_from_values(None, stored_cwd.clone());

        assert_eq!(work_dir, stored_cwd);
    }

    #[test]
    fn resume_with_requested_cwd_uses_explicit_override() {
        let requested_cwd = PathBuf::from("/workspace/override");
        let stored_cwd = PathBuf::from("/workspace/project");

        let work_dir = resume_work_dir_from_values(Some(requested_cwd.clone()), stored_cwd);

        assert_eq!(work_dir, requested_cwd);
    }

    #[test]
    fn running_thread_cannot_reload_model_configuration() {
        assert_eq!(
            thread_reload_preparation(&AgentStatus::Running),
            ThreadReloadPreparation::RejectRunning
        );
    }

    #[test]
    fn completed_thread_is_shutdown_before_reload() {
        assert_eq!(
            thread_reload_preparation(&AgentStatus::Completed(None)),
            ThreadReloadPreparation::Shutdown
        );
    }

    #[test]
    fn stopped_thread_can_reload_without_second_shutdown() {
        assert_eq!(
            thread_reload_preparation(&AgentStatus::Shutdown),
            ThreadReloadPreparation::AlreadyStopped
        );
    }

    #[test]
    fn cross_provider_history_removes_provider_bound_items_and_output_ids() {
        let message = ResponseItemEnvelope::new(ResponseItem::Message {
            id: Some(ResponseItemId::from_server(
                "a4587615-3e5d-45b1-90cd-944cd8f94ae9".to_string(),
            )),
            role: "assistant".to_string(),
            content: vec![ContentItem::OutputText {
                text: "保留的回复".to_string(),
                annotations: None,
                logprobs: None,
            }],
            encrypted_content: None,
            status: None,
            phase: None,
            internal_chat_message_metadata_passthrough: None,
        });
        let reasoning = ResponseItemEnvelope::new(ResponseItem::Reasoning {
            id: None,
            summary: Vec::new(),
            content: Some(vec![ReasoningItemContent::ReasoningText {
                text: "提供商私有推理".to_string(),
            }]),
            encrypted_content: Some("opaque".to_string()),
            internal_chat_message_metadata_passthrough: None,
        });
        let history = vec![
            RolloutItem::ResponseItem(reasoning.clone()),
            RolloutItem::ResponseItem(message.clone()),
            RolloutItem::Compacted(Box::new(CompactedItem {
                message: String::new(),
                replacement_history: Some(vec![reasoning, message]),
                guardian_history: None,
                retained_context: None,
                mcp_resource_origins: None,
                window_number: None,
                first_window_id: None,
                previous_window_id: None,
                window_id: None,
                compaction_response_id: None,
                latest_token_usage_record: None,
                resume_metadata: None,
            })),
        ];

        let prepared = prepare_resume_history(history, ResumeHistoryCompatibility::CrossProvider);

        assert!(matches!(
            prepared.first(),
            Some(RolloutItem::ResponseItem(response)) if response.item.id().is_none()
        ));
        let replacement_history = prepared.iter().find_map(|item| match item {
            RolloutItem::Compacted(compacted) => compacted.replacement_history.as_ref(),
            _ => None,
        });
        assert_eq!(replacement_history.map(Vec::len), Some(1));
        assert!(
            replacement_history
                .and_then(|history| history.first())
                .is_some_and(|response| response.item.id().is_none())
        );
    }

    #[test]
    fn cross_provider_history_preserves_function_call_content_but_clears_output_id() {
        let history = vec![RolloutItem::ResponseItem(ResponseItemEnvelope::new(
            ResponseItem::FunctionCall {
                id: Some(ResponseItemId::from_server(
                    "a4587615-3e5d-45b1-90cd-944cd8f94ae9".to_string(),
                )),
                name: "weather".to_string(),
                namespace: None,
                arguments: r#"{"city":"上海"}"#.to_string(),
                encrypted_function_args: None,
                encrypted_content: None,
                status: None,
                call_id: "call_foreign".to_string(),
                internal_chat_message_metadata_passthrough: None,
            },
        ))];

        let prepared = prepare_resume_history(history, ResumeHistoryCompatibility::CrossProvider);

        assert!(matches!(
            prepared.as_slice(),
            [RolloutItem::ResponseItem(response)]
                if matches!(
                    &response.item,
                    ResponseItem::FunctionCall {
                        id: None,
                        name,
                        arguments,
                        call_id,
                        ..
                    } if name == "weather"
                        && arguments == r#"{"city":"上海"}"#
                        && call_id == "call_foreign"
                )
        ));
    }

    #[test]
    fn same_provider_history_is_unchanged() {
        let history = vec![RolloutItem::ResponseItem(ResponseItemEnvelope::new(
            ResponseItem::Reasoning {
                id: None,
                summary: Vec::new(),
                content: None,
                encrypted_content: Some("opaque".to_string()),
                internal_chat_message_metadata_passthrough: None,
            },
        ))];

        let prepared =
            prepare_resume_history(history.clone(), ResumeHistoryCompatibility::SameProvider);

        assert_eq!(prepared.len(), history.len());
    }
}

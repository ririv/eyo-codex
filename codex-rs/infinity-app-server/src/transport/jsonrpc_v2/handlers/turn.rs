use crate::domain::android_private_path;
use crate::transport::jsonrpc_v2::INTERNAL_ERROR_CODE;
use crate::transport::jsonrpc_v2::INVALID_PARAMS_ERROR_CODE;
use crate::transport::jsonrpc_v2::JsonRpcContext;
use crate::transport::jsonrpc_v2::run_on_runtime;
use codex_app_server_protocol as v2;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_app_server_protocol::Turn;
use codex_app_server_protocol::TurnItemsView;
use codex_app_server_protocol::TurnStatus;
use codex_core::ThreadManager;
use codex_core::validate_environment_ids_and_cwds;
use codex_exec_server::LOCAL_ENVIRONMENT_ID;
use codex_protocol::ThreadId;
use codex_protocol::protocol::AdditionalContextEntry as CoreAdditionalContextEntry;
use codex_protocol::protocol::AgentStatus;
use codex_protocol::protocol::AdditionalContextKind as CoreAdditionalContextKind;
use codex_protocol::protocol::Op;
use codex_protocol::protocol::SandboxPolicy as CoreSandboxPolicy;
use codex_protocol::protocol::ThreadSettingsOverrides;
use codex_protocol::protocol::TurnEnvironmentRequest;
use codex_protocol::protocol::TurnEnvironmentRequests;
use codex_protocol::turn_input::TurnInput;
use codex_protocol::turn_input::TurnInputRequest;
use codex_protocol::turn_input::TurnInputSubmission;
use codex_protocol::turn_input::TurnStartOptions;
use codex_protocol::user_input::UserInput;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path_uri::PathUri;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

pub async fn handle_turn_start(
    ctx: &JsonRpcContext,
    params: v2::TurnStartParams,
) -> Result<v2::TurnStartResponse, JSONRPCErrorError> {
    let thread_id =
        ThreadId::from_string(params.thread_id.as_str()).map_err(|err| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Invalid thread id: {err}"),
            data: None,
        })?;

    let thread_manager = ctx.thread_manager.clone();
    let codex_home = ctx.codex_home.clone();
    let thread_id_for_submit = thread_id;
    let (submission_id, root_turn_id) = run_on_runtime(&ctx.rt_handle, async move {
        submit_turn_with_overrides(thread_manager, thread_id_for_submit, params, codex_home).await
    })
    .await
    .map_err(|err| JSONRPCErrorError {
        code: INTERNAL_ERROR_CODE,
        message: err,
        data: None,
    })?;

    Ok(v2::TurnStartResponse {
        turn: Turn {
            id: submission_id,
            root_turn_id: Some(root_turn_id),
            items: Vec::new(),
            items_view: TurnItemsView::NotLoaded,
            status: TurnStatus::InProgress,
            error: None,
            started_at: None,
            completed_at: None,
            duration_ms: None,
        },
    })
}

const INTERRUPT_SETTLE_WARN_AFTER: std::time::Duration = std::time::Duration::from_secs(10);

pub async fn handle_turn_interrupt(
    ctx: &JsonRpcContext,
    params: v2::TurnInterruptParams,
) -> Result<v2::TurnInterruptResponse, JSONRPCErrorError> {
    let thread_id =
        ThreadId::from_string(params.thread_id.as_str()).map_err(|err| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Invalid thread id: {err}"),
            data: None,
        })?;

    let thread_manager = ctx.thread_manager.clone();
    let handle = ctx.rt_handle.clone();
    handle.spawn(async move {
        let Ok(thread) = thread_manager.get_thread(thread_id).await else {
            log::warn!("turn/interrupt: thread {thread_id} not loaded");
            return;
        };
        match thread.submit(Op::Interrupt).await {
            Ok(submission_id) => {
                log::info!("turn/interrupt: submitted {submission_id} to thread {thread_id}");
            }
            Err(err) => {
                log::warn!("turn/interrupt: submit to thread {thread_id} failed: {err}");
                return;
            }
        }
        // Core 按顺序处理会话指令；停止若迟迟不生效，说明指令循环或任务收尾被卡住。
        tokio::time::sleep(INTERRUPT_SETTLE_WARN_AFTER).await;
        let status = thread.agent_status().await;
        if matches!(status, AgentStatus::PendingInit | AgentStatus::Running) {
            log::warn!(
                "turn/interrupt: thread {thread_id} still {status:?} after {}s",
                INTERRUPT_SETTLE_WARN_AFTER.as_secs()
            );
        }
    });

    Ok(v2::TurnInterruptResponse {})
}

async fn submit_turn_with_overrides(
    thread_manager: Arc<ThreadManager>,
    thread_id: ThreadId,
    params: v2::TurnStartParams,
    codex_home: PathBuf,
) -> Result<(String, String), String> {
    let thread = thread_manager
        .get_thread(thread_id)
        .await
        .map_err(|err| err.to_string())?;

    let items = params
        .input
        .into_iter()
        .map(v2::UserInput::into_core)
        .collect::<Vec<UserInput>>();

    let environments = build_environment_override(
        thread_manager.as_ref(),
        &thread,
        params.cwd,
        params.runtime_workspace_roots,
        params.environments,
        codex_home.as_path(),
    )
    .await?;
    if params.permissions.is_some() {
        return Err(
            "turn/start permissions override is not supported in infinity-app-host yet".to_string(),
        );
    }

    let request = TurnInputRequest::new(TurnInput::UserInput {
        content: items,
        client_id: params.client_user_message_id,
    })
    .with_thread_settings(ThreadSettingsOverrides {
        disabled_plugin_ids: params.disabled_plugin_ids,
        environments,
        runtime_workspace_roots: None,
        profile_workspace_roots: None,
        approval_policy: params.approval_policy.map(v2::AskForApproval::to_core),
        approvals_reviewer: params
            .approvals_reviewer
            .map(v2::ApprovalsReviewer::to_core),
        sandbox_policy: params.sandbox_policy.map(v2_sandbox_policy_to_core),
        permission_profile: None,
        active_permission_profile: None,
        windows_sandbox_level: None,
        model: params.model,
        effort: params.effort.map(Some),
        summary: params.summary,
        service_tier: params.service_tier,
        collaboration_mode: params.collaboration_mode,
        personality: None,
    })
    .on_start(TurnStartOptions {
        final_output_json_schema: params.output_schema,
        turn_trigger: params.turn_trigger,
        parent_turn_id: params.parent_turn_id,
        initiating_agent_path: None,
        root_turn_id: params.root_turn_id,
        service_tier: params.service_tier_for_turn,
        cyber_access_program: params.cyber_access_program.map(Into::into),
        direct_only_tool_namespaces: None,
        prompt_cache_ttl: None,
    })
    .with_additional_context(additional_context_to_core(params.additional_context))
    .with_responses_metadata(params.responsesapi_client_metadata)
    .with_responses_metadata_patch(params.responsesapi_client_metadata_patch);

    let submission = thread
        .start_or_steer_turn(request)
        .await
        .map_err(|err| err.to_string())?;
    match submission {
        TurnInputSubmission::Started {
            turn_id,
            root_turn_id,
        }
        | TurnInputSubmission::Steered {
            turn_id,
            root_turn_id,
        } => Ok((turn_id, root_turn_id)),
        TurnInputSubmission::Accepted => {
            Err("user input unexpectedly resolved as an agent follow-up".to_string())
        }
        TurnInputSubmission::NotSubmitted { reason } => {
            Err(format!("turn input was not submitted: {reason:?}"))
        }
    }
}

fn v2_sandbox_policy_to_core(policy: v2::SandboxPolicy) -> CoreSandboxPolicy {
    policy.to_core()
}

async fn build_environment_override(
    thread_manager: &ThreadManager,
    thread: &codex_core::CodexThread,
    cwd: Option<PathBuf>,
    workspace_roots: Option<Vec<AbsolutePathBuf>>,
    environments: Option<Vec<v2::TurnEnvironmentParams>>,
    codex_home: &std::path::Path,
) -> Result<Option<TurnEnvironmentRequests>, String> {
    if cwd.is_none() && workspace_roots.is_none() && environments.is_none() {
        return Ok(None);
    }

    // 显式 environment 自带 workspace roots；顶层 roots 只服务于默认 environment。
    if let Some(environments) = environments {
        let mut local_environment_cwd = None;
        let environment_requests = environments
            .into_iter()
            .map(|environment| {
                let environment_id = environment.environment_id;
                let cwd = environment_path_to_uri(environment.cwd, &environment_id, codex_home)?;
                if environment_id == LOCAL_ENVIRONMENT_ID {
                    local_environment_cwd = Some(cwd.to_abs_path().map_err(|err| err.to_string())?);
                }
                let workspace_roots = environment
                    .runtime_workspace_roots
                    .map(|roots| {
                        roots
                            .into_iter()
                            .map(|root| environment_path_to_uri(root, &environment_id, codex_home))
                            .collect::<Result<Vec<_>, String>>()
                            .map(deduplicate_path_uris)
                    })
                    .transpose()?
                    .unwrap_or_else(|| vec![cwd.clone()]);
                Ok(TurnEnvironmentRequest {
                    environment_id,
                    cwd,
                    workspace_roots,
                    config: codex_protocol::protocol::EnvironmentConfigState::FromThread,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        validate_environment_ids_and_cwds(
            &thread_manager.environment_manager(),
            environment_requests
                .iter()
                .map(|request| (request.environment_id.as_str(), &request.cwd)),
        )
        .map_err(|err| err.to_string())?;
        // 接收会话由 core 绑定自己的能力根，桥接层只提交调用方请求。
        let snapshot = thread.config_snapshot().await;
        let legacy_fallback_cwd = cwd
            .map(|path| android_private_path::normalize_for_current_app(path.as_path(), codex_home))
            .map(path_buf_to_absolute)
            .transpose()?
            .or(local_environment_cwd)
            .unwrap_or_else(|| snapshot.cwd().clone());

        return Ok(Some(TurnEnvironmentRequests::new(
            legacy_fallback_cwd,
            environment_requests,
        )));
    }

    let snapshot = thread.thread_settings_snapshot().await;
    let current_cwd = snapshot.cwd;
    let legacy_fallback_cwd = cwd
        .map(|path| android_private_path::normalize_for_current_app(path.as_path(), codex_home))
        .map(path_buf_to_absolute)
        .transpose()?
        .unwrap_or_else(|| current_cwd.clone());
    let workspace_roots = match workspace_roots {
        Some(roots) => deduplicate_absolute_paths(
            roots
                .into_iter()
                .map(|root| normalize_absolute_path(root, codex_home))
                .collect::<Result<Vec<_>, String>>()?,
        ),
        None => {
            let mut retargeted_roots = Vec::new();
            for root in snapshot.runtime_workspace_roots.unwrap_or_default() {
                let root = if root == current_cwd {
                    legacy_fallback_cwd.clone()
                } else {
                    root
                };
                if !retargeted_roots.contains(&root) {
                    retargeted_roots.push(root);
                }
            }
            retargeted_roots
        }
    };
    let environment_requests =
        thread_manager.default_environment_requests(&legacy_fallback_cwd, &workspace_roots);

    Ok(Some(TurnEnvironmentRequests::new(
        legacy_fallback_cwd,
        environment_requests,
    )))
}

fn deduplicate_path_uris(paths: Vec<PathUri>) -> Vec<PathUri> {
    paths.into_iter().fold(Vec::new(), |mut unique, path| {
        if !unique.contains(&path) {
            unique.push(path);
        }
        unique
    })
}

fn deduplicate_absolute_paths(paths: Vec<AbsolutePathBuf>) -> Vec<AbsolutePathBuf> {
    paths.into_iter().fold(Vec::new(), |mut unique, path| {
        if !unique.contains(&path) {
            unique.push(path);
        }
        unique
    })
}

fn environment_path_to_uri(
    path: codex_utils_path_uri::LegacyAppPathString,
    environment_id: &str,
    codex_home: &std::path::Path,
) -> Result<PathUri, String> {
    let uri = path.to_inferred_path_uri().ok_or_else(|| {
        format!("invalid absolute path for environment `{environment_id}`: {path}")
    })?;
    if environment_id != LOCAL_ENVIRONMENT_ID {
        // 远端路径只按自身路径约定解析，不能经过 Android 宿主路径规范化。
        return Ok(uri);
    }
    let path = uri.to_abs_path().map_err(|err| err.to_string())?;
    normalize_absolute_path(path, codex_home).map(PathUri::from)
}

fn normalize_absolute_path(
    path: AbsolutePathBuf,
    codex_home: &std::path::Path,
) -> Result<AbsolutePathBuf, String> {
    let normalized = android_private_path::normalize_for_current_app(path.as_path(), codex_home);
    AbsolutePathBuf::from_absolute_path_checked(normalized)
        .map_err(|err| format!("invalid normalized turn/start workspace root: {err}"))
}

fn path_buf_to_absolute(path: PathBuf) -> Result<AbsolutePathBuf, String> {
    AbsolutePathBuf::from_absolute_path_checked(path)
        .map_err(|err| format!("invalid turn/start cwd: {err}"))
}

pub(super) fn additional_context_to_core(
    additional_context: Option<HashMap<String, v2::AdditionalContextEntry>>,
) -> BTreeMap<String, CoreAdditionalContextEntry> {
    additional_context
        .unwrap_or_default()
        .into_iter()
        .map(|(key, entry)| {
            let kind = match entry.kind {
                v2::AdditionalContextKind::Untrusted => CoreAdditionalContextKind::Untrusted,
                v2::AdditionalContextKind::Application => CoreAdditionalContextKind::Application,
            };
            (
                key,
                CoreAdditionalContextEntry {
                    value: entry.value,
                    kind,
                    name: entry.name,
                },
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::LOCAL_ENVIRONMENT_ID;
    use super::environment_path_to_uri;
    use codex_utils_path_uri::LegacyAppPathString;
    use codex_utils_path_uri::PathUri;
    use std::path::Path;

    #[test]
    fn remote_paths_keep_the_target_platform_and_android_scope() {
        let home = Path::new("/data/user/0/com.ririv.infinity/files/codex");
        for (path, uri) in [
            (r"C:\work\repo", "file:///C:/work/repo"),
            (
                "/data/data/com.termux/files/home",
                "file:///data/data/com.termux/files/home",
            ),
            ("/home/user/project", "file:///home/user/project"),
        ] {
            assert_eq!(
                environment_path_to_uri(LegacyAppPathString::from_string(path), "remote", home)
                    .expect("合法远端路径"),
                PathUri::parse(uri).expect("合法路径 URI")
            );
        }
    }

    #[test]
    fn relative_environment_paths_are_rejected() {
        assert!(
            environment_path_to_uri(
                LegacyAppPathString::from_string("relative/repo"),
                LOCAL_ENVIRONMENT_ID,
                Path::new("/tmp/codex")
            )
            .is_err()
        );
    }
}

use crate::transport::jsonrpc_v2::INTERNAL_ERROR_CODE;
use crate::transport::jsonrpc_v2::INVALID_PARAMS_ERROR_CODE;
use crate::transport::jsonrpc_v2::JsonRpcContext;
use codex_app_server_protocol as v2;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_core::config::ConfigBuilder;
use codex_core::exec::ExecCapturePolicy;
use codex_core::exec::ExecExpiration;
use codex_core::exec::ExecParams;
use codex_core::exec::process_exec_tool_call;
use codex_core::exec_env::create_env;
use codex_core::sandboxing::SandboxPermissions;
use codex_core::windows_sandbox::WindowsSandboxLevelExt;
use codex_protocol::config_types::WindowsSandboxLevel;
use codex_protocol::models::PermissionProfile;

pub async fn handle_command_exec(
    ctx: &JsonRpcContext,
    params: v2::CommandExecParams,
) -> Result<v2::CommandExecResponse, JSONRPCErrorError> {
    if params.command.is_empty() {
        return Err(JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: "command must not be empty".to_string(),
            data: None,
        });
    }

    let mut config = ConfigBuilder::default()
        .codex_home(ctx.codex_home.clone())
        .build()
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("Failed to load config for command/exec: {err}"),
            data: None,
        })?;
    crate::domain::config_policy::apply(&mut config);

    let cwd = params
        .cwd
        .map(codex_utils_absolute_path::AbsolutePathBuf::from_absolute_path)
        .transpose()
        .map_err(|err| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("invalid cwd: {err}"),
            data: None,
        })?
        .unwrap_or_else(|| config.cwd.clone());
    let env = create_env(&config.permissions.shell_environment_policy, None);
    let timeout_ms = params
        .timeout_ms
        .and_then(|timeout_ms| u64::try_from(timeout_ms).ok());
    let windows_sandbox_level = WindowsSandboxLevel::from_config(&config);
    if params.sandbox_policy.is_some() && params.permission_profile.is_some() {
        return Err(JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: "sandboxPolicy and permissionProfile cannot both be set".to_string(),
            data: None,
        });
    }
    let permission_profile = match (params.sandbox_policy, params.permission_profile) {
        (Some(policy), None) => {
            let policy = policy.to_core();
            config
                .permissions
                .can_set_legacy_sandbox_policy(&policy, cwd.as_path())
                .map_err(|err| JSONRPCErrorError {
                    code: INVALID_PARAMS_ERROR_CODE,
                    message: format!("invalid sandbox policy: {err}"),
                    data: None,
                })?;
            PermissionProfile::from_legacy_sandbox_policy(&policy)
        }
        (None, Some(profile)) => {
            return Err(JSONRPCErrorError {
                code: INVALID_PARAMS_ERROR_CODE,
                message: format!(
                    "command/exec permissionProfile is not implemented in mobile runtime yet: {profile}"
                ),
                data: None,
            });
        }
        (None, None) => config.permissions.permission_profile().clone(),
        (Some(_), Some(_)) => unreachable!(),
    };
    let exec_params = ExecParams {
        command: params.command,
        cwd,
        expiration: timeout_ms
            .map(ExecExpiration::from)
            .unwrap_or(ExecExpiration::DefaultTimeout),
        capture_policy: ExecCapturePolicy::ShellTool,
        env,
        network_environment_id: None,
        network: None,
        sandbox_permissions: SandboxPermissions::UseDefault,
        windows_sandbox_level,
        justification: None,
        arg0: None,
    };
    let output = process_exec_tool_call(
        exec_params,
        &permission_profile,
        &config.cwd,
        &config.workspace_roots,
        &config.codex_linux_sandbox_exe,
        &config.codex_self_exe,
        config
            .features
            .enabled(codex_features::Feature::UseLinuxSandboxBwrap),
        None,
    )
    .await
    .map_err(|err| JSONRPCErrorError {
        code: INTERNAL_ERROR_CODE,
        message: format!("command execution failed: {err}"),
        data: None,
    })?;

    Ok(v2::CommandExecResponse {
        exit_code: output.exit_code,
        stdout: output.stdout.text,
        stderr: output.stderr.text,
    })
}

pub async fn handle_feedback_upload(
    _ctx: &JsonRpcContext,
    _params: v2::FeedbackUploadParams,
) -> Result<v2::FeedbackUploadResponse, JSONRPCErrorError> {
    // Intentionally left as a stub for now; mobile runtime has not wired
    // app-server-equivalent feedback snapshot/upload plumbing yet.
    Err(JSONRPCErrorError {
        code: INTERNAL_ERROR_CODE,
        message: "feedback/upload is not implemented in mobile runtime yet".to_string(),
        data: None,
    })
}

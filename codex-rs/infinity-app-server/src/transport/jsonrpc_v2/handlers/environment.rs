use crate::transport::jsonrpc_v2::INTERNAL_ERROR_CODE;
use crate::transport::jsonrpc_v2::INVALID_REQUEST_ERROR_CODE;
use crate::transport::jsonrpc_v2::JsonRpcContext;
use codex_app_server_protocol as v2;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_exec_server::EnvironmentObservedStatus;

pub async fn handle_environment_info(
    ctx: &JsonRpcContext,
    params: v2::EnvironmentInfoParams,
) -> Result<v2::EnvironmentInfoResponse, JSONRPCErrorError> {
    let environment_id = params.environment_id;
    let environment = ctx
        .thread_manager
        .environment_manager()
        .get_environment(&environment_id)
        .ok_or_else(|| JSONRPCErrorError {
            code: INVALID_REQUEST_ERROR_CODE,
            message: format!("unknown environment id `{environment_id}`"),
            data: None,
        })?;
    let info = environment
        .force_info()
        .await
        .map_err(|error| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("failed to get info for environment `{environment_id}`: {error}"),
            data: None,
        })?;

    Ok(v2::EnvironmentInfoResponse {
        shell: v2::EnvironmentShellInfo {
            name: info.shell.name,
            path: info.shell.path,
        },
        cwd: info.cwd,
    })
}

pub async fn handle_environment_status(
    ctx: &JsonRpcContext,
    params: v2::EnvironmentStatusParams,
) -> Result<v2::EnvironmentStatusResponse, JSONRPCErrorError> {
    let environment_id = params.environment_id;
    let (status, error) = match ctx
        .thread_manager
        .environment_manager()
        .get_environment_status(&environment_id)
        .await
    {
        Some(EnvironmentObservedStatus::Ready) => (v2::EnvironmentStatusKind::Ready, None),
        Some(EnvironmentObservedStatus::Pending) => (v2::EnvironmentStatusKind::Pending, None),
        Some(EnvironmentObservedStatus::Disconnected { error }) => {
            (v2::EnvironmentStatusKind::Disconnected, Some(error))
        }
        None => (
            v2::EnvironmentStatusKind::Unknown,
            Some(format!("unknown environment id `{environment_id}`")),
        ),
    };

    Ok(v2::EnvironmentStatusResponse { status, error })
}

use crate::app::execution_actions::ExecutionHost;
use crate::transport::jsonrpc_v2::{
    INTERNAL_ERROR_CODE, INVALID_PARAMS_ERROR_CODE, INVALID_REQUEST_ERROR_CODE, JsonRpcContext,
    jsonrpc_error, jsonrpc_response,
};
use codex_app_server_protocol::{JSONRPCErrorError, JSONRPCMessage, RequestId};
use infinity_execution_environments::actions::{
    ConnectConfiguredSshParams, ConnectSavedSshParams, Service, VerifyHostParams,
};
use infinity_execution_environments::ssh::{Error, Request};
use std::sync::Arc;

pub(super) async fn verify_host(
    ctx: &JsonRpcContext,
    id: RequestId,
    connection_id: u64,
    request: VerifyHostParams,
) -> JSONRPCMessage {
    if !ctx.jsonrpc_state.initialized(connection_id) {
        return not_initialized(id);
    }
    let result = service(ctx).verify_host(request).await;
    action_result(id, result)
}

pub(super) async fn connect(
    ctx: &JsonRpcContext,
    id: RequestId,
    connection_id: u64,
    request: ConnectSavedSshParams,
) -> JSONRPCMessage {
    if !ctx.jsonrpc_state.initialized(connection_id) {
        return not_initialized(id);
    }
    let result = service(ctx).connect_saved_ssh(request).await;
    action_result(id, result)
}

pub(super) async fn connect_configured(
    ctx: &JsonRpcContext,
    id: RequestId,
    connection_id: u64,
    request: ConnectConfiguredSshParams,
) -> JSONRPCMessage {
    if !ctx.jsonrpc_state.initialized(connection_id) {
        return not_initialized(id);
    }
    action_result(id, service(ctx).connect_configured_ssh(request).await)
}

fn service(ctx: &JsonRpcContext) -> Service {
    Service::new(
        ctx.codex_home.clone(),
        ctx.jsonrpc_state.execution_catalog.clone(),
        Arc::new(ExecutionHost::new(&ctx.jsonrpc_state)),
    )
}

fn action_result(id: RequestId, result: Result<impl serde::Serialize, String>) -> JSONRPCMessage {
    match result {
        Ok(output) => jsonrpc_response(id, output),
        Err(message) => jsonrpc_error(
            id,
            JSONRPCErrorError {
                code: INTERNAL_ERROR_CODE,
                message,
                data: None,
            },
        ),
    }
}

pub(super) async fn handle(
    ctx: &JsonRpcContext,
    id: RequestId,
    connection_id: u64,
    request: Request,
) -> JSONRPCMessage {
    if !ctx.jsonrpc_state.initialized(connection_id) {
        return not_initialized(id);
    }
    let store = ctx.jsonrpc_state.execution_catalog.ssh_store();
    let home = ctx.codex_home.clone();
    let (code, message) =
        match tokio::task::spawn_blocking(move || store.request(&home, request)).await {
            Ok(Ok(result)) => return jsonrpc_response(id, result),
            Ok(Err(Error::Invalid(message))) => (INVALID_PARAMS_ERROR_CODE, message.to_owned()),
            Ok(Err(error)) => (INTERNAL_ERROR_CODE, error.to_string()),
            Err(error) => (INTERNAL_ERROR_CODE, error.to_string()),
        };
    jsonrpc_error(
        id,
        JSONRPCErrorError {
            code,
            message,
            data: None,
        },
    )
}

fn not_initialized(id: RequestId) -> JSONRPCMessage {
    jsonrpc_error(
        id,
        JSONRPCErrorError {
            code: INVALID_REQUEST_ERROR_CODE,
            message: "Not initialized".to_owned(),
            data: None,
        },
    )
}

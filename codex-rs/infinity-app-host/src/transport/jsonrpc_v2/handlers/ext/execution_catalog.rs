use crate::transport::jsonrpc_v2::{
    INTERNAL_ERROR_CODE, INVALID_REQUEST_ERROR_CODE, JsonRpcContext, jsonrpc_error,
    jsonrpc_response,
};
use codex_app_server_protocol::{JSONRPCErrorError, JSONRPCMessage, RequestId};

pub(super) async fn platform_providers(
    ctx: &JsonRpcContext,
    id: RequestId,
    connection_id: u64,
) -> JSONRPCMessage {
    if !ctx.jsonrpc_state.initialized(connection_id) {
        return jsonrpc_error(
            id,
            JSONRPCErrorError {
                code: INVALID_REQUEST_ERROR_CODE,
                message: "Not initialized".to_owned(),
                data: None,
            },
        );
    }
    match ctx
        .jsonrpc_state
        .execution_catalog
        .platform_providers()
        .await
    {
        Ok(result) => jsonrpc_response(id, serde_json::json!(result)),
        Err(error) => jsonrpc_error(
            id,
            JSONRPCErrorError {
                code: INTERNAL_ERROR_CODE,
                message: error.to_string(),
                data: None,
            },
        ),
    }
}

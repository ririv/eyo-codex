use codex_app_server_protocol::JSONRPCError;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_app_server_protocol::JSONRPCMessage;
use codex_app_server_protocol::JSONRPCResponse;
use codex_app_server_protocol::RequestId;
use serde_json::Value as JsonValue;

pub(crate) mod app_ui_tools;
mod agent_task_presentation;
mod client_tool_item;
pub(crate) mod timeline_presentation;
mod context;
mod deepseek_search;
pub(crate) mod deepseek_search_rounds;
pub(crate) mod execution_approval;
mod host_interaction;
mod hub;
pub(crate) mod local_execution;
pub(crate) mod model_selection;
pub(crate) mod openai_catalog;
mod remote_preview;
mod router;
mod state;
pub(crate) mod upstream;

pub mod handlers;

pub use context::JsonRpcContext;
pub use hub::JsonRpcEventListener;
pub use router::handle_jsonrpc_to_payload;
#[cfg(feature = "desktop")]
pub use router::handle_jsonrpc_to_payload_for_connection;
pub use state::JsonRpcState;

pub(crate) const UNIFFI_CONNECTION_ID: u64 = 0;
pub(crate) const INVALID_REQUEST_ERROR_CODE: i64 = -32600;
pub(crate) const METHOD_NOT_FOUND_ERROR_CODE: i64 = -32601;
pub(crate) const INVALID_PARAMS_ERROR_CODE: i64 = -32602;
pub(crate) const INTERNAL_ERROR_CODE: i64 = -32603;
pub(crate) const PARSE_ERROR_CODE: i64 = -32700;

pub(crate) fn parse_params<T>(params: Option<JsonValue>) -> Result<T, JSONRPCErrorError>
where
    T: serde::de::DeserializeOwned,
{
    let params = params.ok_or_else(|| JSONRPCErrorError {
        code: INVALID_PARAMS_ERROR_CODE,
        message: "Missing params".to_string(),
        data: None,
    })?;
    serde_json::from_value(params).map_err(|err| JSONRPCErrorError {
        code: INVALID_PARAMS_ERROR_CODE,
        message: format!("Invalid params: {err}"),
        data: None,
    })
}

pub(crate) fn jsonrpc_response<T: serde::Serialize>(id: RequestId, response: T) -> JSONRPCMessage {
    let result = serde_json::to_value(response).unwrap_or(JsonValue::Null);
    JSONRPCMessage::Response(JSONRPCResponse { id, result })
}

pub(crate) fn jsonrpc_error(id: RequestId, error: JSONRPCErrorError) -> JSONRPCMessage {
    JSONRPCMessage::Error(JSONRPCError { error, id })
}
pub(crate) mod project_workspaces;

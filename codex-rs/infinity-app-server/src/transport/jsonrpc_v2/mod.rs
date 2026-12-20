use codex_app_server_protocol::JSONRPCError;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_app_server_protocol::JSONRPCMessage;
use codex_app_server_protocol::JSONRPCResponse;
use codex_app_server_protocol::RequestId;
use serde_json::Value as JsonValue;

mod client_errors;
mod context;
pub(crate) mod dynamic_tool_requests;
mod hub;
mod initialization;
mod router;
mod state;

pub mod handlers;

pub use context::JsonRpcContext;
pub use hub::JsonRpcEventListener;
pub use router::handle_jsonrpc_to_payload;
pub use router::handle_jsonrpc_to_payload_for_connection;
pub(crate) use router::run_on_runtime;
pub use state::InteractionReference;
pub use state::JsonRpcState;
pub use state::LoginCancelHandle;
pub(crate) use state::PendingRequest;

pub(crate) const METHOD_NOT_FOUND_ERROR_CODE: i64 = -32601;
pub(crate) const INVALID_REQUEST_ERROR_CODE: i64 = -32600;
pub(crate) const INVALID_PARAMS_ERROR_CODE: i64 = -32602;
pub(crate) const INTERNAL_ERROR_CODE: i64 = -32603;
pub(crate) const PARSE_ERROR_CODE: i64 = -32700;
pub(crate) const DEFAULT_MODEL_PROVIDER: &str = "openai";

pub(crate) fn jsonrpc_response<T: serde::Serialize>(id: RequestId, response: T) -> JSONRPCMessage {
    let result = serde_json::to_value(response).unwrap_or(JsonValue::Null);
    JSONRPCMessage::Response(JSONRPCResponse { id, result })
}

pub(crate) fn jsonrpc_error(id: RequestId, error: JSONRPCErrorError) -> JSONRPCMessage {
    JSONRPCMessage::Error(JSONRPCError { error, id })
}

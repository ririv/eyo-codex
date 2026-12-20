//! Infinity 已停用的自有 app-server；应用不依赖本 crate。

#![recursion_limit = "256"]

mod app;
pub mod domain;
pub mod transport;

pub use app::instance;
pub use domain::session;
pub use domain::session_options;
pub use transport::jsonrpc_v2::InteractionReference;
pub use transport::jsonrpc_v2::JsonRpcContext;
pub use transport::jsonrpc_v2::JsonRpcEventListener;
pub use transport::jsonrpc_v2::JsonRpcState;
pub use transport::jsonrpc_v2::handle_jsonrpc_to_payload;
pub use transport::jsonrpc_v2::handle_jsonrpc_to_payload_for_connection;

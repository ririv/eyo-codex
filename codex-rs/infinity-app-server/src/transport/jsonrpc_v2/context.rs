use crate::instance::InstanceRegistry;
use crate::transport::jsonrpc_v2::JsonRpcState;
use codex_core::StateDbHandle;
use codex_core::ThreadManager;
use codex_core::config::Config;
use codex_thread_store::ThreadStore;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use tokio::runtime::Handle;

#[derive(Clone)]
pub struct JsonRpcContext {
    pub rt_handle: Handle,
    pub config: Arc<Config>,
    pub state_db: Option<StateDbHandle>,
    pub thread_store: Arc<dyn ThreadStore>,
    pub thread_manager: Arc<ThreadManager>,
    pub auth_manager: Arc<codex_login::AuthManager>,
    pub env_vars: Arc<Mutex<HashMap<String, String>>>,
    pub instances: Arc<InstanceRegistry>,
    pub codex_home: PathBuf,
    pub jsonrpc_state: Arc<JsonRpcState>,
}

impl JsonRpcContext {
    /// 由外部传输在连接真正断开时调用，不依赖具体平台监听器。
    pub fn disconnect(&self, connection_id: u64) {
        self.jsonrpc_state.hub().remove_listener(connection_id);
        let removed = self.jsonrpc_state.remove_connection(connection_id);
        for request in removed.abandoned_dynamic_tool_calls {
            super::dynamic_tool_requests::submit_dynamic_tool_call_failure(
                Arc::clone(&self.thread_manager),
                self.rt_handle.clone(),
                request,
                super::dynamic_tool_requests::DynamicToolCallFailure::ClientDisconnected,
            );
        }
    }
}

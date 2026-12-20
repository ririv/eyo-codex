use crate::app::global_state::GlobalCoreState;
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
    pub fn new(state: &GlobalCoreState) -> Self {
        Self {
            rt_handle: state.rt.handle().clone(),
            config: state.config.clone(),
            state_db: state.state_db.clone(),
            thread_store: state.thread_store.clone(),
            thread_manager: state.thread_manager.clone(),
            auth_manager: state.auth_manager.clone(),
            env_vars: state.env_vars.clone(),
            instances: state.instances.clone(),
            codex_home: state.codex_home.clone(),
            jsonrpc_state: state.jsonrpc_state.clone(),
        }
    }
}

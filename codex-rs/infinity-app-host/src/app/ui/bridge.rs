pub mod args;
mod error;
pub(crate) mod settings;

pub(crate) use self::error::UiBridgeError;
use crate::app::global_state::GlobalCoreState;
use crate::instance::Instance;
use crate::instance::InstanceId;
use crate::instance::InstanceRegistry;
use crate::instance::PRIMARY_INSTANCE_ID;
use crate::transport::jsonrpc_v2::JsonRpcState;
use codex_core::StateDbHandle;
use codex_core::ThreadManager;
use codex_core::config::Config;
use codex_login::AuthManager;
use codex_thread_store::ThreadStore;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use tokio::runtime::Handle;

pub struct GlobalContext {
    pub rt_handle: Handle,
    pub config: Arc<Config>,
    pub state_db: Option<StateDbHandle>,
    pub thread_store: Arc<dyn ThreadStore>,
    pub thread_manager: Arc<ThreadManager>,
    pub auth_manager: Arc<AuthManager>,
    pub codex_home: PathBuf,
    pub env_vars: Arc<Mutex<HashMap<String, String>>>,
    pub instances: Arc<InstanceRegistry>,
    pub jsonrpc_state: Arc<JsonRpcState>,
}

impl GlobalContext {
    pub fn new(state: &GlobalCoreState) -> Self {
        Self {
            rt_handle: state.rt.handle().clone(),
            config: state.config.clone(),
            state_db: state.state_db.clone(),
            thread_store: state.thread_store.clone(),
            thread_manager: state.thread_manager.clone(),
            auth_manager: state.auth_manager.clone(),
            codex_home: state.codex_home.clone(),
            env_vars: state.env_vars.clone(),
            instances: Arc::clone(&state.instances),
            jsonrpc_state: state.jsonrpc_state.clone(),
        }
    }

    pub fn instance_ctx(&self, instance_id: InstanceId) -> Result<InstanceContext, UiBridgeError> {
        let instance = if instance_id == PRIMARY_INSTANCE_ID {
            self.instances.primary()
        } else {
            self.instances.get(instance_id).ok_or_else(|| {
                UiBridgeError::Internal(format!("Instance {instance_id} not found"))
            })?
        };

        Ok(InstanceContext {
            instance,
            rt_handle: self.rt_handle.clone(),
            config: self.config.clone(),
            state_db: self.state_db.clone(),
            thread_store: self.thread_store.clone(),
            thread_manager: self.thread_manager.clone(),
            auth_manager: self.auth_manager.clone(),
            instances: self.instances.clone(),
            env_vars: self.env_vars.clone(),
            codex_home: self.codex_home.clone(),
            jsonrpc_state: self.jsonrpc_state.clone(),
        })
    }
}

pub struct InstanceContext {
    pub instance: Arc<Instance>,
    pub rt_handle: Handle,
    pub config: Arc<Config>,
    pub state_db: Option<StateDbHandle>,
    pub thread_store: Arc<dyn ThreadStore>,
    pub thread_manager: Arc<ThreadManager>,
    pub auth_manager: Arc<AuthManager>,
    pub instances: Arc<InstanceRegistry>,
    pub env_vars: Arc<Mutex<HashMap<String, String>>>,
    pub codex_home: PathBuf,
    pub jsonrpc_state: Arc<JsonRpcState>,
}

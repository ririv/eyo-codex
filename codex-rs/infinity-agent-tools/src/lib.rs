//! Registers Infinity's fixed, Rust-native Agent tools through Codex extensions.

mod conversation;
mod execution_actions;
mod execution_environment;

use std::{path::PathBuf, sync::Arc};

use codex_core::ThreadManager;
use codex_core::config::Config;
use codex_extension_api::ExtensionRegistryBuilder;
pub use conversation::ConversationHost;
use infinity_execution_environments::Catalog;

/// The fixed tools belonging to one host runtime.
pub struct AgentTools {
    conversation: Arc<conversation::ConversationTools>,
    execution_environment: Arc<execution_environment::ExecutionEnvironmentTools>,
}

impl AgentTools {
    /// Creates the tool families with their host-owned dependencies.
    pub fn new(
        codex_home: PathBuf,
        catalog: Arc<Catalog>,
        actions: Option<Arc<infinity_execution_environments::actions::Service>>,
        conversation_host: Arc<dyn ConversationHost>,
    ) -> Self {
        Self {
            conversation: Arc::new(conversation::ConversationTools::new(conversation_host)),
            execution_environment: Arc::new(execution_environment::ExecutionEnvironmentTools::new(
                codex_home, catalog, actions,
            )),
        }
    }

    /// Installs tool families before the host creates its thread manager.
    pub fn install(&self, registry: &mut ExtensionRegistryBuilder<Config>) {
        registry.tool_contributor(self.conversation.clone());
        registry.thread_lifecycle_contributor(self.conversation.clone());
        registry.tool_contributor(self.execution_environment.clone());
        registry.thread_lifecycle_contributor(self.execution_environment.clone());
    }

    /// Attaches the runtime's thread manager once it is available.
    pub fn attach(&self, manager: &Arc<ThreadManager>) {
        self.conversation.attach(manager);
        self.execution_environment.attach(manager);
    }
}

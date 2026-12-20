//! Installs Eyo extensions through upstream host hooks.
use crate::transport::jsonrpc_v2::JsonRpcState;
use codex_app_server::host_hooks::{AppServerControl, AppServerHooks, QueueDispatchAdmission};
use codex_core::{ThreadManager, config::Config};
use infinity_agent_tools::AgentTools;
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

pub(crate) struct Services {
    pub manager: Arc<ThreadManager>,
    pub auth: Arc<codex_login::AuthManager>,
    pub config: Arc<Config>,
    pub store: Arc<dyn codex_thread_store::ThreadStore>,
    pub state_db: Option<codex_core::StateDbHandle>,
}

pub(crate) enum HostStartup {
    AwaitingServices(oneshot::Sender<Services>),
    AwaitingControl {
        sender: oneshot::Sender<Services>,
        services: Services,
    },
    Ready,
}

pub(crate) struct HostHooks {
    pub(crate) _storage_paths: Option<codex_state::storage_paths::StoragePathLease>,
    pub startup: Mutex<HostStartup>,
    pub state: Arc<JsonRpcState>,
    pub(super) agent_tools: AgentTools,
    pub local_execution: crate::global_state::LocalProcessExecution,
    pub code_mode: Option<Arc<dyn codex_code_mode_protocol::CodeModeSessionProvider>>,
    pub spawn: Option<Arc<dyn infinity_exec_hooks::local::LocalProcessSpawnProvider>>,
}

struct ProductContext;

impl codex_extension_api::ContextContributor for ProductContext {
    fn contribute_thread_context<'a>(
        &'a self,
        _session: &'a codex_extension_api::ExtensionData,
        _thread: &'a codex_extension_api::ExtensionData,
        _step: &'a codex_extension_api::ExtensionData,
    ) -> codex_extension_api::ExtensionFuture<'a, Vec<codex_extension_api::PromptFragment>> {
        Box::pin(async {
            vec![codex_extension_api::PromptFragment::developer_policy(
                "The current app and its assistant are named Eyo. Codex is the underlying agent runtime, not the assistant's name. Distinguish Eyo from the selected model and its provider.",
                codex_extension_api::ContentItemKind("eyo.product_identity".into()),
            )]
        })
    }
}

impl AppServerHooks for HostHooks {
    fn cloud_config_bundle_loader_factory(
        &self,
    ) -> codex_app_server::host_hooks::CloudConfigBundleLoaderFactory {
        crate::domain::account_policy::cloud_config_bundle_loader
    }

    fn install_product_extensions(
        &self,
        builder: &mut codex_extension_api::ExtensionRegistryBuilder<Config>,
        _auth: Arc<codex_login::AuthManager>,
        _config: &Config,
    ) {
        // 恢复会话可能沿用之前保存的模板，当前宿主身份由线程上下文提供。
        builder.prompt_contributor(Arc::new(ProductContext));
    }

    fn model_catalog_factory(
        &self,
        config: &Config,
    ) -> Arc<dyn codex_model_provider::ModelCatalogFactory> {
        Arc::new(infinity_model_provider::InfinityModelCatalogFactory(
            codex_models_manager::manager::ModelCatalogSettings::disk(
                config.codex_home.to_path_buf(),
            ),
        ))
    }
    fn install_extensions(
        &self,
        builder: &mut codex_extension_api::ExtensionRegistryBuilder<Config>,
    ) {
        let model_connection_policy = Arc::new(
            super::model_connection_policy::ModelConnectionPolicy(
                self.state.model_connections.clone(),
            ),
        );
        builder.thread_lifecycle_contributor(model_connection_policy.clone());
        builder.turn_lifecycle_contributor(model_connection_policy);
        builder.thread_lifecycle_contributor(Arc::new(
            crate::transport::jsonrpc_v2::deepseek_search_rounds::TrackSearchRounds(
                Arc::downgrade(&self.state),
            ),
        ));
        builder.thread_lifecycle_contributor(Arc::new(
            crate::transport::jsonrpc_v2::model_selection::ApplyModelSelectionOnIdle(
                Arc::downgrade(&self.state),
            ),
        ));
        builder.thread_lifecycle_contributor(Arc::new(
            crate::domain::account_policy::LocalHistoryPolicy,
        ));
        builder.thread_lifecycle_contributor(Arc::new(
            crate::domain::provider_history::ProviderHistoryExtension,
        ));
        builder.thread_lifecycle_contributor(Arc::new(
            crate::transport::jsonrpc_v2::project_workspaces::RestoreOnReady(Arc::downgrade(
                &self.state,
            )),
        ));
        crate::plugin_host::install_runtime_plugin_tools(
            builder,
            self.state.application_plugin_tools.clone(),
        );
        let client_tools = Arc::new(crate::adapters::client_tools::ClientToolContributor {
            state: Arc::downgrade(&self.state),
            local_execution: self.local_execution,
        });
        builder.tool_contributor(client_tools.clone());
        builder.thread_lifecycle_contributor(client_tools);
        self.agent_tools.install(builder);
        if let Some(provider) = &self.spawn {
            builder.thread_lifecycle_contributor(Arc::new(
                crate::app::local_process_extension::LocalProcessSpawnExtension::new(
                    provider.clone(),
                ),
            ));
        }
    }
    fn queue_dispatch_admission(&self) -> Option<Arc<QueueDispatchAdmission>> {
        let state = Arc::downgrade(&self.state);
        Some(Arc::new(move |thread_id| -> Option<Box<dyn Send>> {
            let state = state.upgrade()?;
            let permit = state
                .model_selections
                .admit_queued_turn(&state.workspace_admission, thread_id)?;
            if crate::transport::jsonrpc_v2::deepseek_search_rounds::defer_queued_turn(
                &state, thread_id,
            ) {
                return None;
            }
            Some(Box::new(permit))
        }))
    }
    fn environment_manager(
        &self,
        config: &Config,
    ) -> Option<Arc<codex_exec_server::EnvironmentManager>> {
        Some(Arc::new(super::local_environment::create(
            self.local_execution,
            config
                .http_client_factory()
                .with_network_policy(config.application_network_policy.clone()),
            Arc::downgrade(&self.state),
        )))
    }
    fn code_mode_session_provider(
        &self,
    ) -> Option<Arc<dyn codex_code_mode_protocol::CodeModeSessionProvider>> {
        self.code_mode.clone()
    }
    fn thread_manager_created(
        &self,
        manager: Arc<ThreadManager>,
        auth: Arc<codex_login::AuthManager>,
        config: Arc<Config>,
        store: Arc<dyn codex_thread_store::ThreadStore>,
        state_db: Option<codex_core::StateDbHandle>,
    ) {
        self.agent_tools.attach(&manager);
        assert!(self.state.project_store.set(Arc::clone(&store)).is_ok());
        // 账号和工作区变更有独立的同步入口，在对外提供服务前统一关闭。
        manager.plugins_manager().disable_curated_repo_sync();
        assert!(
            self.state
                .execution_thread_manager
                .set(Arc::downgrade(&manager))
                .is_ok()
        );
        let services = Services {
            manager,
            auth,
            config,
            store,
            state_db,
        };
        let mut startup = self.startup.lock().unwrap();
        let HostStartup::AwaitingServices(sender) =
            std::mem::replace(&mut *startup, HostStartup::Ready)
        else {
            panic!("上游服务初始化顺序错误");
        };
        *startup = HostStartup::AwaitingControl { sender, services };
    }
    fn ready(&self, control: AppServerControl) {
        self.state
            .upstream
            .control
            .set(control)
            .ok()
            .expect("上游控制只安装一次");
        let HostStartup::AwaitingControl { sender, services } =
            std::mem::replace(&mut *self.startup.lock().unwrap(), HostStartup::Ready)
        else {
            panic!("上游控制初始化顺序错误");
        };
        let _ = sender.send(services);
    }
}

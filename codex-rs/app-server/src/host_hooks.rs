//! 应用自有传输与运行时服务的注入边界。

use codex_core::ThreadManager;
use codex_core::config::Config;
use codex_extension_api::ExtensionRegistryBuilder;
use codex_model_provider::ModelCatalogFactory;
use std::sync::Arc;

pub use codex_queue_extension::QueueDispatchAdmission;

/// The account scope of a managed policy lookup.
pub enum CloudConfigAccount {
    Active(Arc<codex_login::AuthManager>),
    Saved(codex_login::CodexAuth),
}

pub type CloudConfigBundleLoaderFactory = for<'a> fn(
    CloudConfigAccount,
    &'a Config,
    Option<String>,
    codex_http_client::HttpClientFactory,
    Option<&'a codex_config::ConfigServerResolution>,
) -> futures::future::BoxFuture<'a, codex_config::CloudConfigBundleLoader>;

fn default_cloud_config_bundle_loader<'a>(
    account: CloudConfigAccount,
    config: &'a Config,
    discovery_url: Option<String>,
    factory: codex_http_client::HttpClientFactory,
    previous: Option<&'a codex_config::ConfigServerResolution>,
) -> futures::future::BoxFuture<'a, codex_config::CloudConfigBundleLoader> {
    Box::pin(async move {
        match account {
            CloudConfigAccount::Active(auth) => {
                codex_cloud_config::managed_config_bundle_loader(
                    auth,
                    discovery_url,
                    config.codex_home.to_path_buf(),
                    factory,
                    config.config_layer_stack.requirements_toml(),
                    previous,
                )
                .await
            }
            CloudConfigAccount::Saved(auth) => {
                codex_cloud_config::saved_account_config_bundle_loader(auth, discovery_url, factory)
            }
        }
    })
}

pub trait AppServerHooks: Send + Sync {
    /// 创建宿主选择的云配置来源；模型认证与本地安全配置不由此接口替换。
    fn cloud_config_bundle_loader_factory(&self) -> CloudConfigBundleLoaderFactory {
        default_cloud_config_bundle_loader
    }

    /// Installs product-owned prompt policy separately from shared runtime capabilities.
    fn install_product_extensions(
        &self,
        builder: &mut ExtensionRegistryBuilder<Config>,
        auth: Arc<codex_login::AuthManager>,
        config: &Config,
    ) {
        codex_git_attribution::install(
            builder,
            auth,
            config.chatgpt_base_url.clone(),
            config.http_client_factory(),
        );
    }

    fn model_catalog_factory(&self, config: &Config) -> Arc<dyn ModelCatalogFactory> {
        Arc::new(codex_models_manager::manager::ModelCatalogSettings::disk(
            config.codex_home.to_path_buf(),
        ))
    }

    fn install_extensions(&self, _builder: &mut ExtensionRegistryBuilder<Config>) {}

    fn queue_dispatch_admission(&self) -> Option<Arc<QueueDispatchAdmission>> {
        None
    }

    fn environment_manager(
        &self,
        _config: &Config,
    ) -> Option<Arc<codex_exec_server::EnvironmentManager>> {
        None
    }

    fn code_mode_session_provider(
        &self,
    ) -> Option<Arc<dyn codex_code_mode::CodeModeSessionProvider>> {
        None
    }

    fn thread_manager_created(
        &self,
        _manager: Arc<ThreadManager>,
        _auth: Arc<codex_login::AuthManager>,
        _config: Arc<Config>,
        _store: Arc<dyn codex_thread_store::ThreadStore>,
        _state_db: Option<codex_rollout::StateDbHandle>,
    ) {
    }

    fn ready(&self, _control: AppServerControl) {}
}

pub(crate) struct DefaultHooks;
impl AppServerHooks for DefaultHooks {}

/// 宿主生命周期操作复用标准协议的线程卸载流程。
#[derive(Clone)]
pub struct AppServerControl(pub(crate) std::sync::Weak<crate::message_processor::MessageProcessor>);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ThreadReloadMcpPolicy {
    Reconnect,
    PreserveUnchanged,
}

impl AppServerControl {
    pub async fn reload_thread(
        &self,
        connection_id: u64,
        request_id: codex_app_server_protocol::RequestId,
        params: codex_app_server_protocol::ThreadResumeParams,
        mcp: ThreadReloadMcpPolicy,
    ) -> Result<(), codex_app_server_protocol::JSONRPCErrorError> {
        let processor = self
            .0
            .upgrade()
            .ok_or_else(|| crate::error_code::internal_error("app-server is closed"))?;
        processor
            .reload_thread(
                crate::outgoing_message::ConnectionRequestId {
                    connection_id: crate::outgoing_message::ConnectionId(connection_id),
                    request_id,
                },
                params,
                mcp,
            )
            .await
    }
}

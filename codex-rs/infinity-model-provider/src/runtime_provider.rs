use std::path::PathBuf;
use std::sync::Arc;

use crate::runtime_catalog::DeepseekRuntimeCatalog;
use codex_api::ApiError;
use codex_api::Provider;
use codex_api::SharedAuthProvider;
use codex_api::TransportError;
use codex_features::RuntimeAuthMode;
use codex_login::AuthManager;
use codex_login::CodexAuth;
use codex_model_provider::ModelCatalogFactory;
use codex_model_provider::ModelProvider;
use codex_model_provider::ModelProviderFuture;
use codex_model_provider::ProviderAccountResult;
use codex_model_provider::ProviderAuthScope;
use codex_model_provider::ProviderCapabilities;
use codex_model_provider::ProviderUnauthorizedRecovery;
use codex_model_provider::ResolvedProviderAuth;
use codex_model_provider::SharedModelProvider;
use codex_model_provider::create_model_provider;
use codex_model_provider_info::ModelProviderInfo;
use codex_model_provider_info::WireApi;
use codex_models_manager::cache::ModelsCache;
use codex_models_manager::manager::ModelCatalogSettings;
use codex_models_manager::manager::SharedModelsManager;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::openai_models::ModelsResponse;
use codex_runtime_agent_instance::RuntimeAuthManager;

#[cfg(test)]
#[path = "runtime_configuration_tests.rs"]
mod configuration_tests;

/// 在模型目录初始化之前检查自有协议的必要配置。
pub fn validate_model_configuration(
    provider: &ModelProviderInfo,
    provider_id: &str,
    has_model_catalog: bool,
) -> std::io::Result<()> {
    if provider.wire_api != WireApi::AnthropicMessages {
        return Ok(());
    }
    if !has_model_catalog && DeepseekRuntimeCatalog::from_provider(provider).is_none() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "Model provider `{provider_id}` uses Anthropic Messages and requires `model_catalog_json`"
            ),
        ));
    }
    validate_anthropic_endpoint(provider)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error.to_string()))
}

fn validate_anthropic_endpoint(provider: &ModelProviderInfo) -> CodexResult<()> {
    if provider.base_url.is_none() {
        return Err(CodexErr::InvalidRequest(format!(
            "model provider `{}` uses wire_api `anthropic_messages` but base_url is not set",
            provider.name
        )));
    }
    Ok(())
}

/// Adapts an upstream provider without replacing its selected credential owner.
pub fn adapt_model_provider(provider: SharedModelProvider) -> SharedModelProvider {
    let info = provider.info();
    let wire_api = info.wire_api;
    // 只有自带凭据、且没有上游认证配置的普通 Provider 不继承全局登录。
    let provider = if !info.requires_openai_auth
        && !info.is_amazon_bedrock()
        && !info.is_gcp()
        && info.auth.is_none()
        && info.gateway_oauth.is_none()
    {
        create_model_provider(info.clone(), /*auth_manager*/ None)
    } else {
        provider
    };
    match wire_api {
        WireApi::Responses => provider,
        WireApi::AnthropicMessages => {
            Arc::new(AnthropicMessagesRuntimeProvider { inner: provider })
        }
    }
}

/// Applies the same provider policy to startup and thread catalogs using the upstream factory.
pub struct InfinityModelCatalogFactory(pub ModelCatalogSettings);

impl ModelCatalogFactory for InfinityModelCatalogFactory {
    fn build(
        &self,
        provider: SharedModelProvider,
        config_model_catalog: Option<ModelsResponse>,
        api_key_model_discovery_default: bool,
    ) -> SharedModelsManager {
        let presets = crate::model_presets::for_provider(provider.info());
        let catalog = if let Some(source) = DeepseekRuntimeCatalog::from_provider(provider.info())
            && provider.info().wire_api == WireApi::Responses
            && config_model_catalog.is_none()
        {
            let mut settings = self.0.clone();
            settings.api_key_model_discovery_default = api_key_model_discovery_default;
            // 用官方目录，禁止把上游内置 GPT 模型列给当前 DeepSeek 连接。
            Arc::new(
                codex_models_manager::manager::OpenAiModelsManager::with_settings(
                    settings,
                    Arc::new(source),
                    None,
                )
                .with_provider_catalog(),
            ) as SharedModelsManager
        } else {
            self.0.build(
                adapt_model_provider(provider),
                config_model_catalog,
                api_key_model_discovery_default,
            )
        };
        crate::model_presets::apply_to_catalog(catalog, presets)
    }

    fn set_api_key_model_discovery_enabled(&self, enabled: bool) {
        self.0.set_api_key_model_discovery_enabled(enabled);
    }
}

/// Restricts the generic provider to capabilities supported by Infinity's
/// Anthropic Messages adapter.
#[derive(Debug)]
struct AnthropicMessagesRuntimeProvider {
    inner: SharedModelProvider,
}

impl ModelProvider for AnthropicMessagesRuntimeProvider {
    fn info(&self) -> &ModelProviderInfo {
        self.inner.info()
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            reasoning_summaries: false,
            image_generation: false,
            web_search: false,
            external_web_access: false,
            remote_compaction: codex_model_provider::RemoteCompactionSupport::Unsupported,
        }
    }

    fn approval_review_preferred_model(&self) -> &'static str {
        self.inner.approval_review_preferred_model()
    }

    fn memory_extraction_preferred_model(&self) -> &'static str {
        self.inner.memory_extraction_preferred_model()
    }

    fn memory_consolidation_preferred_model(&self) -> &'static str {
        self.inner.memory_consolidation_preferred_model()
    }

    fn supports_attestation(&self) -> bool {
        self.inner.supports_attestation()
    }

    fn auth_manager(&self) -> Option<Arc<AuthManager>> {
        self.inner.auth_manager()
    }

    fn runtime_auth(&self) -> Option<&(Arc<RuntimeAuthManager>, RuntimeAuthMode)> {
        self.inner.runtime_auth()
    }

    fn gateway_auth_manager(
        &self,
    ) -> std::io::Result<Option<Arc<codex_model_provider::GatewayAuthManager>>> {
        self.inner.gateway_auth_manager()
    }

    fn auth_recovery_messages(&self) -> Option<codex_model_provider::ProviderAuthRecoveryMessages> {
        self.inner.auth_recovery_messages()
    }

    fn responses_api_provider<'a>(
        &'a self,
        routing_context: &'a codex_model_provider::WorkspaceRoutingContext,
    ) -> ModelProviderFuture<'a, CodexResult<codex_model_provider::ResolvedResponsesProvider>> {
        Box::pin(async move {
            validate_anthropic_endpoint(self.info())?;
            self.inner.responses_api_provider(routing_context).await
        })
    }

    fn is_recoverable_auth_error(&self, error: &TransportError) -> bool {
        self.inner.is_recoverable_auth_error(error)
    }

    fn recover_from_unauthorized(
        &self,
    ) -> ModelProviderFuture<'_, CodexResult<ProviderUnauthorizedRecovery>> {
        self.inner.recover_from_unauthorized()
    }

    fn auth(&self) -> ModelProviderFuture<'_, Option<CodexAuth>> {
        self.inner.auth()
    }

    fn account_state(&self) -> ProviderAccountResult {
        self.inner.account_state()
    }

    fn map_api_error(&self, error: ApiError) -> CodexErr {
        self.inner.map_api_error(error)
    }

    fn api_provider(&self) -> ModelProviderFuture<'_, CodexResult<Provider>> {
        Box::pin(async move {
            validate_anthropic_endpoint(self.info())?;
            self.inner.api_provider().await
        })
    }

    fn request_provider_and_auth(
        &self,
        scope: Option<ProviderAuthScope>,
    ) -> ModelProviderFuture<'_, CodexResult<(Provider, ResolvedProviderAuth)>> {
        Box::pin(async move {
            validate_anthropic_endpoint(self.info())?;
            self.inner.request_provider_and_auth(scope).await
        })
    }

    fn runtime_base_url(&self) -> ModelProviderFuture<'_, CodexResult<Option<String>>> {
        self.inner.runtime_base_url()
    }

    fn api_auth(&self) -> ModelProviderFuture<'_, CodexResult<SharedAuthProvider>> {
        self.inner.api_auth()
    }

    fn api_auth_for_scope(
        &self,
        scope: ProviderAuthScope,
    ) -> ModelProviderFuture<'_, CodexResult<ResolvedProviderAuth>> {
        self.inner.api_auth_for_scope(scope)
    }

    fn request_auth(
        &self,
        scope: Option<ProviderAuthScope>,
    ) -> ModelProviderFuture<'_, CodexResult<ResolvedProviderAuth>> {
        self.inner.request_auth(scope)
    }

    fn compose_auth(
        &self,
        resolved: ResolvedProviderAuth,
    ) -> ModelProviderFuture<'_, CodexResult<ResolvedProviderAuth>> {
        self.inner.compose_auth(resolved)
    }

    fn models_manager(
        &self,
        codex_home: PathBuf,
        config_model_catalog: Option<ModelsResponse>,
    ) -> SharedModelsManager {
        self.models_manager_with_settings(
            config_model_catalog,
            ModelCatalogSettings::disk(codex_home),
        )
    }

    fn models_manager_with_settings(
        &self,
        config_model_catalog: Option<ModelsResponse>,
        settings: ModelCatalogSettings,
    ) -> SharedModelsManager {
        if let Some(model_catalog) = config_model_catalog {
            return self
                .inner
                .models_manager_with_settings(Some(model_catalog), settings);
        }
        let Some(catalog) = DeepseekRuntimeCatalog::from_provider(self.info()) else {
            panic!("Messages 必须配置显式目录，或使用 DeepSeek 的官方目录");
        };
        Arc::new(
            codex_models_manager::manager::OpenAiModelsManager::with_settings(
                settings,
                Arc::new(catalog),
                None,
            )
            .with_provider_catalog(),
        )
    }

    fn models_manager_without_cache(
        &self,
        config_model_catalog: Option<ModelsResponse>,
    ) -> SharedModelsManager {
        self.models_manager_with_settings(config_model_catalog, ModelCatalogSettings::default())
    }

    fn models_manager_with_cache(
        &self,
        config_model_catalog: Option<ModelsResponse>,
        cache: Arc<dyn ModelsCache>,
    ) -> SharedModelsManager {
        self.models_manager_with_settings(
            config_model_catalog,
            ModelCatalogSettings::with_cache(cache),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deepseek_provider_info() -> ModelProviderInfo {
        ModelProviderInfo {
            name: "DeepSeek".to_string(),
            base_url: Some("https://api.deepseek.com".to_string()),
            env_key: Some("DEEPSEEK_API_KEY".to_string()),
            requires_openai_auth: false,
            ..ModelProviderInfo::default()
        }
    }

    fn anthropic_provider_info() -> ModelProviderInfo {
        ModelProviderInfo {
            wire_api: WireApi::AnthropicMessages,
            ..ModelProviderInfo::default()
        }
    }

    #[test]
    fn anthropic_messages_disables_unsupported_capabilities() {
        let provider = adapt_model_provider(create_model_provider(anthropic_provider_info(), None));

        assert_eq!(
            provider.capabilities(),
            ProviderCapabilities {
                reasoning_summaries: false,
                image_generation: false,
                web_search: false,
                external_web_access: false,
                remote_compaction: codex_model_provider::RemoteCompactionSupport::Unsupported,
            }
        );
    }

    #[test]
    fn provider_with_own_credentials_does_not_inherit_codex_auth_manager() {
        let auth_manager = AuthManager::from_auth_for_testing(CodexAuth::from_api_key("codex-key"));

        let provider = adapt_model_provider(create_model_provider(
            deepseek_provider_info(),
            Some(auth_manager),
        ));

        assert!(provider.auth_manager().is_none());
    }

    #[test]
    fn provider_requiring_openai_auth_inherits_codex_auth_manager() {
        let auth_manager = AuthManager::from_auth_for_testing(CodexAuth::from_api_key("codex-key"));
        let mut provider_info = deepseek_provider_info();
        provider_info.requires_openai_auth = true;

        let provider = adapt_model_provider(create_model_provider(
            provider_info,
            Some(Arc::clone(&auth_manager)),
        ));

        assert!(provider.auth_manager().is_some());
    }

    #[test]
    #[should_panic(expected = "Messages 必须配置显式目录")]
    fn anthropic_messages_requires_explicit_model_catalog() {
        let provider = adapt_model_provider(create_model_provider(anthropic_provider_info(), None));
        let _ = provider.models_manager(PathBuf::from("."), None);
    }
}

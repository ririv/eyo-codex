//! Applies Eyo identity and tool defaults without mutating provider catalogs.

use crate::responses_code_mode::{is_official_deepseek_endpoint, responses_endpoint};
use codex_http_client::HttpClientFactory;
use codex_login::AuthManager;
use codex_model_provider_info::ModelProviderInfo;
use codex_models_manager::manager::{
    ModelsManager, ModelsManagerFuture, RefreshStrategy, RefreshedModelCatalog, SharedModelsManager,
};
use codex_models_manager::{CatalogModel, ModelsManagerConfig};
use codex_protocol::config_types::CollaborationModeMask;
use codex_protocol::openai_models::{ModelInfo, ModelPreset, ModelsResponse, ToolMode};
use serde::Deserialize;
use std::sync::{Arc, LazyLock};
use tokio::sync::{TryLockError, watch};

static DEEPSEEK: LazyLock<ModelPresets> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../presets/deepseek/models.json"))
        .expect("内置 DeepSeek 模型预设格式无效")
});

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModelPresets {
    models: Vec<Preset>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Preset {
    slug: String,
    tool_mode: ToolMode,
}

pub(crate) fn for_provider(provider: &ModelProviderInfo) -> Option<&'static ModelPresets> {
    responses_endpoint(provider)
        .filter(|url| is_official_deepseek_endpoint(url))
        .map(|_| &*DEEPSEEK)
}

pub(crate) fn apply_to_catalog(
    inner: SharedModelsManager,
    presets: Option<&'static ModelPresets>,
) -> SharedModelsManager {
    Arc::new(PresetCatalog { inner, presets })
}

#[derive(Debug)]
struct PresetCatalog {
    inner: SharedModelsManager,
    presets: Option<&'static ModelPresets>,
}

// 只改上游模板中用于自称的语句，保留模型名、工具名和其它产品引用。
fn product_instructions(template: &str) -> Option<String> {
    const CLI: &str = "You are a coding agent running in the Codex CLI, a terminal-based coding assistant. Codex CLI is an open source project led by OpenAI.";
    const CLI_NOTE: &str = "Within this context, Codex refers to the open-source agentic coding interface (not the old Codex language model built by OpenAI).\n\n";
    if let Some(rest) = template.strip_prefix(CLI) {
        return Some(format!(
            "You are Eyo, an AI assistant in the Eyo app.{}",
            rest.replacen(CLI_NOTE, "", 1)
        ));
    }
    let rest = template.strip_prefix("You are Codex,")?;
    let rest = rest
        .replace("As Codex,", "As Eyo,")
        .replace("inner life as Codex:", "inner life as Eyo:");
    Some(format!("You are Eyo,{rest}"))
}

impl ModelsManager for PresetCatalog {
    fn get_model_info<'a>(
        &'a self,
        model: &'a str,
        config: &'a ModelsManagerConfig,
    ) -> ModelsManagerFuture<'a, CatalogModel> {
        Box::pin(async move {
            let mut resolved = self.inner.get_model_info(model, config).await;
            if config.base_instructions.is_none()
                && let Some(instructions) = resolved
                    .model
                    .model_messages
                    .as_ref()
                    .and_then(|messages| messages.instructions_template.as_deref())
                    .and_then(product_instructions)
            {
                Arc::make_mut(&mut resolved.model)
                    .model_messages
                    .get_or_insert_default()
                    .instructions_template = Some(instructions.into());
            }
            // 只补默认值；服务端和用户目录的显式模式都保留。
            if resolved.model.tool_mode.is_none()
                && let Some(presets) = self.presets
                && let Some(preset) = presets
                    .models
                    .iter()
                    .find(|preset| preset.slug == resolved.model.slug)
            {
                Arc::make_mut(&mut resolved.model).tool_mode = Some(preset.tool_mode);
            }
            resolved
        })
    }

    fn needs_initialization(&self) -> bool {
        self.inner.needs_initialization()
    }

    fn ensure_initialized(&self, factory: HttpClientFactory) -> ModelsManagerFuture<'_, ()> {
        self.inner.ensure_initialized(factory)
    }

    fn model_catalog_updates(&self) -> Option<watch::Receiver<Option<Arc<RefreshedModelCatalog>>>> {
        self.inner.model_catalog_updates()
    }

    fn refreshed_model_catalog(&self) -> Option<Arc<[ModelInfo]>> {
        self.inner.refreshed_model_catalog()
    }

    fn refresh_originator_catalogs(
        &self,
        factory: HttpClientFactory,
    ) -> ModelsManagerFuture<'_, ()> {
        self.inner.refresh_originator_catalogs(factory)
    }

    fn for_originator(&self, originator: &str) -> Option<SharedModelsManager> {
        self.inner
            .for_originator(originator)
            .map(|inner| apply_to_catalog(inner, self.presets))
    }

    fn set_api_key_model_discovery_enabled(&self, enabled: bool) {
        self.inner.set_api_key_model_discovery_enabled(enabled);
    }

    fn list_models(
        &self,
        strategy: RefreshStrategy,
        factory: HttpClientFactory,
    ) -> ModelsManagerFuture<'_, Vec<ModelPreset>> {
        self.inner.list_models(strategy, factory)
    }

    fn raw_model_catalog(
        &self,
        strategy: RefreshStrategy,
        factory: HttpClientFactory,
    ) -> ModelsManagerFuture<'_, ModelsResponse> {
        self.inner.raw_model_catalog(strategy, factory)
    }

    fn model_catalog_with_origins(
        &self,
        strategy: RefreshStrategy,
        factory: HttpClientFactory,
    ) -> ModelsManagerFuture<'_, Vec<CatalogModel>> {
        self.inner.model_catalog_with_origins(strategy, factory)
    }

    fn refresh_after_auth_change(&self, factory: HttpClientFactory) -> ModelsManagerFuture<'_, ()> {
        self.inner.refresh_after_auth_change(factory)
    }

    fn get_remote_models(&self) -> ModelsManagerFuture<'_, Vec<ModelInfo>> {
        self.inner.get_remote_models()
    }

    fn try_get_remote_models(&self) -> Result<Vec<ModelInfo>, TryLockError> {
        self.inner.try_get_remote_models()
    }

    fn auth_manager(&self) -> Option<&AuthManager> {
        self.inner.auth_manager()
    }

    fn build_available_models(&self, models: Vec<ModelInfo>) -> Vec<ModelPreset> {
        self.inner.build_available_models(models)
    }

    fn list_collaboration_modes(&self) -> Vec<CollaborationModeMask> {
        self.inner.list_collaboration_modes()
    }

    fn try_list_models(&self) -> Result<Vec<ModelPreset>, TryLockError> {
        self.inner.try_list_models()
    }

    fn get_default_model<'a>(
        &'a self,
        model: &'a Option<String>,
        allow_provider_model_fallback: bool,
        strategy: RefreshStrategy,
        factory: HttpClientFactory,
    ) -> ModelsManagerFuture<'a, String> {
        self.inner
            .get_default_model(model, allow_provider_model_fallback, strategy, factory)
    }

    fn refresh_if_new_etag(
        &self,
        etag: String,
        factory: HttpClientFactory,
    ) -> ModelsManagerFuture<'_, ()> {
        self.inner.refresh_if_new_etag(etag, factory)
    }
}

#[cfg(test)]
#[path = "model_presets_tests.rs"]
mod tests;

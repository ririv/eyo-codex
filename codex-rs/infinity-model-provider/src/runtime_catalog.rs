use codex_client::HttpClientFactory;
use codex_model_provider_info::ModelProviderInfo;
use codex_model_provider_info::WireApi;
use codex_models_manager::manager::ModelsEndpointClient;
use codex_models_manager::manager::ModelsEndpointFuture;
use codex_models_manager::manager::ModelsEndpointResponse;
use codex_models_manager::model_info::model_info_from_slug;
use codex_protocol::error::CodexErr;
use codex_protocol::openai_models::InputModality;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::openai_models::ModelVisibility;
use codex_protocol::openai_models::ReasoningEffortPreset;
use http::HeaderMap;
use http::HeaderValue;
use sha2::Digest;

use crate::catalog::CatalogAdapter;
use crate::catalog::CatalogModel;
use crate::catalog::ReasoningCapability;
use crate::catalog::fetch_model_catalog;
use crate::connection_settings::DEEPSEEK_API_KEY;
use crate::connection_settings::DEEPSEEK_CATALOG_BASE_URL;
use crate::connection_settings::DEEPSEEK_MESSAGES_BASE_URL;

#[derive(Debug)]
pub(crate) struct DeepseekRuntimeCatalog {
    env_key: String,
    wire_api: WireApi,
}

impl DeepseekRuntimeCatalog {
    pub(crate) fn from_provider(provider: &ModelProviderInfo) -> Option<Self> {
        let env_key = provider.env_key.as_ref()?;
        let official = match provider.wire_api {
            WireApi::AnthropicMessages => {
                env_key == DEEPSEEK_API_KEY
                    && provider.base_url.as_deref() == Some(DEEPSEEK_MESSAGES_BASE_URL)
            }
            WireApi::Responses => crate::responses_code_mode::responses_endpoint(provider)
                .is_some_and(crate::responses_code_mode::is_official_deepseek_endpoint),
        };
        official.then(|| Self {
            env_key: env_key.clone(),
            wire_api: provider.wire_api,
        })
    }

    fn api_key(&self) -> Option<String> {
        std::env::var(&self.env_key)
            .ok()
            .filter(|key| !key.trim().is_empty())
    }
}

impl ModelsEndpointClient for DeepseekRuntimeCatalog {
    fn identity(&self) -> Option<String> {
        self.api_key()
            .map(|key| catalog_identity(&key, self.wire_api))
    }

    fn has_command_auth(&self) -> bool {
        false
    }

    fn uses_codex_backend(&self) -> ModelsEndpointFuture<'_, bool> {
        Box::pin(std::future::ready(false))
    }

    fn supports_api_key_models(&self) -> bool {
        true
    }

    fn has_provider_api_key(&self) -> bool {
        true
    }

    fn list_models<'a>(
        &'a self,
        _client_version: &'a str,
        http_client_factory: HttpClientFactory,
    ) -> ModelsEndpointFuture<'a, codex_protocol::error::Result<ModelsEndpointResponse>> {
        Box::pin(async move {
            let key = self
                .api_key()
                .ok_or_else(|| CodexErr::InvalidRequest("DeepSeek 缺少 API 密钥".into()))?;
            let mut auth = HeaderValue::from_str(&format!("Bearer {key}"))
                .map_err(|_| CodexErr::InvalidRequest("DeepSeek API 密钥格式无效".into()))?;
            auth.set_sensitive(true);
            let headers = HeaderMap::from_iter([(http::header::AUTHORIZATION, auth)]);
            let models = fetch_model_catalog(
                &http_client_factory,
                DEEPSEEK_CATALOG_BASE_URL,
                headers,
                CatalogAdapter::Deepseek,
            )
            .await
            .map_err(|error| CodexErr::InvalidRequest(error.to_string()))?;
            Ok(ModelsEndpointResponse {
                models: models
                    .into_iter()
                    .map(|model| runtime_model(model, self.wire_api))
                    .collect::<Result<_, _>>()?,
                etag: None,
                identity: catalog_identity(&key, self.wire_api),
            })
        })
    }
}

fn catalog_identity(key: &str, wire_api: WireApi) -> String {
    let mut digest = sha2::Sha256::new();
    digest.update(match wire_api {
        WireApi::AnthropicMessages => b"infinity:deepseek:messages:catalog:v1\0".as_slice(),
        WireApi::Responses => b"infinity:deepseek:responses:catalog:v1\0".as_slice(),
    });
    digest.update(key);
    format!("{:x}", digest.finalize())
}

fn runtime_model(model: CatalogModel, wire_api: WireApi) -> Result<ModelInfo, CodexErr> {
    let mut info = model_info_from_slug(&model.model);
    info.display_name = model.display_name;
    info.description = (!model.description.is_empty()).then_some(model.description);
    info.visibility = ModelVisibility::List;
    info.context_window = model
        .context_window
        .and_then(|value| i64::try_from(value).ok());
    info.max_context_window = info.context_window;
    // Messages 输入适配仅接受文本；Responses 可读取官方目录声明的图片能力。
    info.input_modalities = vec![InputModality::Text];
    if wire_api == WireApi::Responses
        && model
            .input_modalities
            .as_ref()
            .is_some_and(|list| list.iter().any(|value| value == "image"))
    {
        info.input_modalities.push(InputModality::Image);
    }
    info.supports_reasoning_summary_parameter = false;
    if let ReasoningCapability::Supported {
        options,
        default_effort,
        ..
    } = model.reasoning
    {
        info.supported_reasoning_levels = options
            .into_iter()
            .map(|option| {
                Ok(ReasoningEffortPreset {
                    effort: option
                        .reasoning_effort
                        .parse()
                        .map_err(CodexErr::InvalidRequest)?,
                    description: option.description,
                })
            })
            .collect::<Result<_, CodexErr>>()?;
        info.default_reasoning_level = default_effort
            .map(|effort| effort.parse())
            .transpose()
            .map_err(CodexErr::InvalidRequest)?;
    }
    Ok(info)
}

//! Validates API connection settings and separates credentials, definitions, and preferences.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

pub(crate) const OPENCODE_GO_CATALOG_BASE_URL: &str = "https://opencode.ai/inference/go/v1";
const OPENCODE_GO_RESPONSES_BASE_URL: &str = "https://opencode.ai/inference/go/openai/v1";
pub(crate) const DEEPSEEK_API_KEY: &str = "DEEPSEEK_API_KEY";
pub(crate) const DEEPSEEK_CATALOG_BASE_URL: &str = "https://api.deepseek.com/";
pub(crate) const DEEPSEEK_MESSAGES_BASE_URL: &str = "https://api.deepseek.com/anthropic";
pub const DEEPSEEK_STANDALONE_WEB_SEARCH: &str = "DEEPSEEK_STANDALONE_WEB_SEARCH";

/// Identifies the connection type that owns the standalone search preference.
pub fn is_deepseek_responses(
    provider_id: &str,
    provider: &codex_model_provider_info::ModelProviderInfo,
) -> bool {
    provider_id == ApiProvider::Deepseek.id()
        && matches!(
            provider.wire_api,
            codex_model_provider_info::WireApi::Responses
        )
        && provider.base_url.is_some()
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ApiProvider {
    OpenaiApi,
    Deepseek,
    OpencodeGo,
    Anthropic,
    Custom,
}

impl ApiProvider {
    pub const ALL: [Self; 5] = [
        Self::OpenaiApi,
        Self::Deepseek,
        Self::OpencodeGo,
        Self::Anthropic,
        Self::Custom,
    ];

    fn identity(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::OpenaiApi => ("openai-api", "OPENAI_API", "OpenAI API"),
            Self::Deepseek => ("deepseek", "DEEPSEEK", "DeepSeek"),
            Self::OpencodeGo => ("opencode-go", "OPENCODE_GO", "OpenCode Go"),
            Self::Anthropic => ("anthropic", "ANTHROPIC", "Anthropic"),
            Self::Custom => ("custom", "CUSTOM", "Custom"),
        }
    }

    fn supports(self, wire_api: WireApi) -> bool {
        match self {
            Self::OpenaiApi | Self::OpencodeGo => matches!(wire_api, WireApi::Responses),
            Self::Anthropic => matches!(wire_api, WireApi::Messages),
            Self::Deepseek | Self::Custom => true,
        }
    }

    pub fn id(self) -> &'static str {
        self.identity().0
    }

    pub fn field_key(self, field: &str) -> String {
        format!("{}_{field}", self.identity().1)
    }

    /// Clears only the process variable owned by this API connection.
    pub fn remove_from_environment(self, env: &mut BTreeMap<String, String>) {
        env.remove(&self.field_key("API_KEY"));
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WireApi {
    Responses,
    Messages,
}

impl From<codex_model_provider_info::WireApi> for WireApi {
    fn from(value: codex_model_provider_info::WireApi) -> Self {
        match value {
            codex_model_provider_info::WireApi::Responses => Self::Responses,
            codex_model_provider_info::WireApi::AnthropicMessages => Self::Messages,
        }
    }
}

impl WireApi {
    pub fn settings_value(self) -> &'static str {
        match self {
            Self::Responses => "responses",
            Self::Messages => "messages",
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelConnectionSettings {
    pub provider_id: ApiProvider,
    pub api_key: String,
    pub model_id: String,
    pub base_url: String,
    pub wire_api: WireApi,
    pub model_inventory: ModelInventory,
    pub standalone_web_search: Option<bool>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModelInventory {
    manual: Vec<ManualModel>,
    excluded: Vec<String>,
    order: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ManualModel {
    id: String,
    name: String,
}

/// Model picker preferences that are not process environment variables.
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelConnectionPreferences {
    pub model_id: String,
    pub model_inventory: ModelInventory,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub standalone_web_search: Option<bool>,
    /// The catalog address only when the runtime endpoint differs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog_base_url: Option<String>,
}

#[derive(Serialize)]
pub struct ProviderDefinition {
    name: &'static str,
    base_url: String,
    wire_api: &'static str,
    env_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    env_http_headers: Option<BTreeMap<&'static str, String>>,
    requires_openai_auth: bool,
    supports_websockets: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    supports_standalone_web_search: Option<bool>,
}

pub struct PreparedModelConnection {
    pub provider_id: &'static str,
    pub env_patch: BTreeMap<String, String>,
    pub definition: ProviderDefinition,
    pub preferences: ModelConnectionPreferences,
    pub wire_api: WireApi,
}

impl PreparedModelConnection {
    pub fn responses_endpoint(&self) -> Option<&str> {
        (self.definition.wire_api == "responses").then_some(self.definition.base_url.as_str())
    }
}

pub fn prepare_model_connection(
    settings: ModelConnectionSettings,
) -> Result<PreparedModelConnection, &'static str> {
    if !settings.provider_id.supports(settings.wire_api) {
        return Err("模型连接不支持该接口类型");
    }
    if !matches!(settings.provider_id, ApiProvider::Custom) && settings.api_key.trim().is_empty() {
        return Err("请填写 API 密钥");
    }
    let url = reqwest::Url::parse(&settings.base_url).map_err(|_| "模型接口地址无效")?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("模型接口地址必须是 HTTP 或 HTTPS");
    }
    if matches!(settings.provider_id, ApiProvider::OpencodeGo)
        && url.as_str() != OPENCODE_GO_RESPONSES_BASE_URL
    {
        return Err("OpenCode Go 必须使用官方接口地址");
    }
    let unique_ids = |ids: Vec<&str>| {
        let mut seen = HashSet::new();
        ids.into_iter()
            .all(|id| !id.trim().is_empty() && seen.insert(id))
    };
    let inventory = &settings.model_inventory;
    if !unique_ids(
        inventory
            .manual
            .iter()
            .map(|model| model.id.as_str())
            .collect(),
    ) || inventory
        .manual
        .iter()
        .any(|model| model.name.trim().is_empty())
        || !unique_ids(inventory.excluded.iter().map(String::as_str).collect())
        || !unique_ids(inventory.order.iter().map(String::as_str).collect())
    {
        return Err("模型列表配置无效");
    }
    let (provider_id, _, name) = settings.provider_id.identity();
    let api_key_name = settings.provider_id.field_key("API_KEY");
    let config_wire = match settings.wire_api {
        WireApi::Responses => "responses",
        WireApi::Messages => "anthropic_messages",
    };
    let base_url = settings.base_url;
    let runtime_base_url = match (settings.provider_id, settings.wire_api) {
        (ApiProvider::Deepseek, WireApi::Messages) if url.as_str() == DEEPSEEK_CATALOG_BASE_URL => {
            DEEPSEEK_MESSAGES_BASE_URL.to_owned()
        }
        _ => base_url.clone(),
    };
    let env_http_headers = (matches!(settings.wire_api, WireApi::Messages)
        && !settings.api_key.trim().is_empty())
    .then(|| BTreeMap::from([("x-api-key", api_key_name.clone())]));
    let deepseek_search = matches!(settings.provider_id, ApiProvider::Deepseek)
        .then(|| settings.standalone_web_search.unwrap_or(true));
    let catalog_base_url = (base_url != runtime_base_url).then_some(base_url);
    Ok(PreparedModelConnection {
        provider_id,
        env_patch: BTreeMap::from([(api_key_name.clone(), settings.api_key)]),
        definition: ProviderDefinition {
            name,
            base_url: runtime_base_url,
            wire_api: config_wire,
            env_key: api_key_name,
            env_http_headers,
            requires_openai_auth: false,
            supports_websockets: false,
            supports_standalone_web_search: deepseek_search
                .map(|enabled| enabled && matches!(settings.wire_api, WireApi::Responses)),
        },
        preferences: ModelConnectionPreferences {
            model_id: settings.model_id,
            model_inventory: settings.model_inventory,
            standalone_web_search: deepseek_search,
            catalog_base_url,
        },
        wire_api: settings.wire_api,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn remove_only_erases_the_target_connections_fields() {
        let mut env = BTreeMap::from([
            ("DEEPSEEK_API_KEY".into(), "test-key".into()),
            ("DEEPSEEK_EXTRA".into(), "keep".into()),
            ("CUSTOM_API_KEY".into(), "keep".into()),
        ]);
        ApiProvider::Deepseek.remove_from_environment(&mut env);
        assert_eq!(
            env,
            BTreeMap::from([
                ("DEEPSEEK_EXTRA".into(), "keep".into()),
                ("CUSTOM_API_KEY".into(), "keep".into())
            ])
        );
    }

    #[test]
    fn definition_references_the_shared_env_key_without_saving_the_secret() {
        let form = serde_json::from_value(json!({
            "providerId": "deepseek", "apiKey": "test-key",
            "baseUrl": DEEPSEEK_CATALOG_BASE_URL, "modelId": "",
            "wireApi": "messages", "modelInventory": { "manual": [], "excluded": [], "order": [] }
        }))
        .unwrap();
        let output = prepare_model_connection(form).unwrap();
        assert_eq!(output.provider_id, "deepseek");
        assert_eq!(
            output.env_patch,
            BTreeMap::from([("DEEPSEEK_API_KEY".into(), "test-key".into())])
        );
        assert_eq!(output.wire_api.settings_value(), "messages");
        let definition = serde_json::to_value(output.definition).unwrap();
        assert_eq!(definition["env_key"], "DEEPSEEK_API_KEY");
        assert_eq!(definition["wire_api"], "anthropic_messages");
        assert_eq!(definition["supports_standalone_web_search"], false);
        assert_eq!(definition["base_url"], DEEPSEEK_MESSAGES_BASE_URL);
        assert_eq!(
            output.preferences.catalog_base_url.as_deref(),
            Some(DEEPSEEK_CATALOG_BASE_URL)
        );
        assert_eq!(
            definition["env_http_headers"]["x-api-key"],
            DEEPSEEK_API_KEY
        );
        assert!(!definition.to_string().contains("test-key"));
    }

    #[test]
    fn deepseek_responses_enables_search_by_default_and_preserves_explicit_opt_out() {
        let form = json!({
            "providerId": "deepseek", "apiKey": "test-key",
            "baseUrl": DEEPSEEK_CATALOG_BASE_URL, "modelId": "deepseek-flash",
            "wireApi": "responses", "modelInventory": { "manual": [], "excluded": [], "order": [] }
        });
        for (requested, expected) in [(None, true), (Some(false), false)] {
            let mut form = form.clone();
            if let Some(requested) = requested {
                form["standaloneWebSearch"] = json!(requested);
            }
            let prepared = prepare_model_connection(serde_json::from_value(form).unwrap()).unwrap();
            assert_eq!(prepared.preferences.standalone_web_search, Some(expected));
            let definition = serde_json::to_value(prepared.definition).unwrap();
            assert_eq!(definition["supports_standalone_web_search"], expected);
        }
    }

    #[test]
    fn go_connection_uses_responses_and_its_own_key() {
        let form = serde_json::from_value(json!({
            "providerId": "opencode-go", "apiKey": "test-key",
            "baseUrl": OPENCODE_GO_RESPONSES_BASE_URL, "modelId": "deepseek-v4-pro",
            "wireApi": "responses", "modelInventory": { "manual": [], "excluded": [], "order": [] }
        }))
        .unwrap();
        let output = prepare_model_connection(form).unwrap();
        let definition = serde_json::to_value(output.definition).unwrap();
        assert_eq!(output.provider_id, "opencode-go");
        assert_eq!(definition["wire_api"], "responses");
        assert_eq!(definition["base_url"], OPENCODE_GO_RESPONSES_BASE_URL);
        assert_eq!(definition["env_key"], "OPENCODE_GO_API_KEY");
        assert!(definition.get("supports_standalone_web_search").is_none());
        assert_eq!(output.env_patch["OPENCODE_GO_API_KEY"], "test-key");
        assert!(!definition.to_string().contains("test-key"));
    }
}

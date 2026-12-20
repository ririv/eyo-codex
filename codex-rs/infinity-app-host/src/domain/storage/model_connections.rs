//! Stores the application-owned model settings and tool format as one record per connection.

use super::{StorageError, read_config_toml_struct_from_codex_home, read_env_vars, write_atomic};
use infinity_model_provider::connection_settings::{
    ApiProvider, DEEPSEEK_STANDALONE_WEB_SEARCH, ModelConnectionPreferences, WireApi,
};
use infinity_model_provider::responses_code_mode::{CodeModeTransport, responses_preset};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;
use std::sync::RwLock;

const FILE_NAME: &str = "model-connections.json";

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ModelConnection {
    preferences: ModelConnectionPreferences,
    #[serde(skip_serializing_if = "Option::is_none")]
    responses: Option<ResponsesPolicy>,
}

impl ModelConnection {
    fn configured_transport(&self, fingerprint: &str) -> Option<CodeModeTransport> {
        self.responses
            .as_ref()
            .filter(|policy| policy.endpoint_fingerprint == fingerprint)
            .map(|policy| policy.code_mode_transport)
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ResponsesPolicy {
    endpoint_fingerprint: String,
    code_mode_transport: CodeModeTransport,
}

pub(crate) struct ModelConnections {
    home: PathBuf,
    records: RwLock<BTreeMap<String, ModelConnection>>,
}

impl ModelConnections {
    pub(crate) fn open(home: &Path) -> Result<Self, StorageError> {
        let records = match std::fs::read(home.join(FILE_NAME)) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(error) if error.kind() == ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            home: home.to_owned(),
            records: RwLock::new(records),
        })
    }

    pub(crate) fn save(
        &self,
        provider_id: &str,
        preferences: ModelConnectionPreferences,
        responses_endpoint: Option<&str>,
    ) -> Result<(), StorageError> {
        let mut current = self.records.write().expect("模型连接设置锁发生中毒");
        let responses = responses_endpoint.map(|endpoint| {
            let endpoint_fingerprint = endpoint_fingerprint(endpoint);
            let code_mode_transport = current
                .get(provider_id)
                .and_then(|entry| entry.configured_transport(&endpoint_fingerprint))
                .unwrap_or_else(|| responses_preset(endpoint));
            ResponsesPolicy {
                endpoint_fingerprint,
                code_mode_transport,
            }
        });
        let mut next = current.clone();
        next.insert(
            provider_id.to_owned(),
            ModelConnection {
                preferences,
                responses,
            },
        );
        self.write(&next)?;
        *current = next;
        Ok(())
    }

    pub(crate) fn remove(&self, provider_id: &str) -> Result<(), StorageError> {
        let mut current = self.records.write().expect("模型连接设置锁发生中毒");
        if !current.contains_key(provider_id) {
            return Ok(());
        }
        let mut next = current.clone();
        next.remove(provider_id);
        self.write(&next)?;
        *current = next;
        Ok(())
    }

    fn write(&self, records: &BTreeMap<String, ModelConnection>) -> Result<(), StorageError> {
        write_atomic(&self.home, FILE_NAME, &serde_json::to_vec(records)?)
    }

    pub(crate) fn standalone_web_search(&self, provider_id: &str) -> Option<bool> {
        self.records
            .read()
            .expect("模型连接设置锁发生中毒")
            .get(provider_id)
            .and_then(|entry| entry.preferences.standalone_web_search)
    }

    pub(crate) fn code_mode_transport(
        &self,
        provider_id: &str,
        endpoint: Option<&str>,
    ) -> CodeModeTransport {
        let Some(endpoint) = endpoint else {
            return CodeModeTransport::Freeform;
        };
        let fingerprint = endpoint_fingerprint(endpoint);
        let records = self.records.read().expect("模型连接设置锁发生中毒");
        records
            .get(provider_id)
            .and_then(|entry| entry.configured_transport(&fingerprint))
            .unwrap_or_else(|| responses_preset(endpoint))
    }

    /// Projects the three storage sources into the settings screen's existing wire format.
    pub(crate) fn load_settings(&self) -> Result<BTreeMap<String, String>, StorageError> {
        let mut view = read_env_vars(&self.home)?.as_map().clone();
        let config = read_config_toml_struct_from_codex_home(&self.home)?;
        let records = self.records.read().expect("模型连接设置锁发生中毒");
        project_model_settings(&mut view, &config, &records)?;
        Ok(view)
    }
}

fn endpoint_fingerprint(endpoint: &str) -> String {
    // Code Mode 只需要判断接口是否相同，不记录地址原文。
    format!(
        "{:x}",
        Sha256::digest(endpoint.trim_end_matches('/').as_bytes())
    )
}

fn project_model_settings(
    view: &mut BTreeMap<String, String>,
    config: &codex_config::config_toml::ConfigToml,
    records: &BTreeMap<String, ModelConnection>,
) -> Result<(), StorageError> {
    view.remove(DEEPSEEK_STANDALONE_WEB_SEARCH);
    for kind in ApiProvider::ALL {
        for field in ["BASE_URL", "WIRE_API", "MODEL_NAME", "MODEL_LIST"] {
            view.remove(&kind.field_key(field));
        }
        let Some(provider) = config.model_providers.get(kind.id()) else {
            continue;
        };
        let preference = records.get(kind.id()).map(|entry| &entry.preferences);
        if let Some(base_url) = preference
            .and_then(|entry| entry.catalog_base_url.as_ref())
            .or(provider.base_url.as_ref())
        {
            view.insert(kind.field_key("BASE_URL"), base_url.clone());
        }
        view.insert(
            kind.field_key("WIRE_API"),
            WireApi::from(provider.wire_api).settings_value().into(),
        );
        if let Some(preference) = preference {
            view.insert(kind.field_key("MODEL_NAME"), preference.model_id.clone());
            view.insert(
                kind.field_key("MODEL_LIST"),
                serde_json::to_string(&preference.model_inventory)?,
            );
            if matches!(kind, ApiProvider::Deepseek)
                && let Some(enabled) = preference.standalone_web_search
            {
                view.insert(DEEPSEEK_STANDALONE_WEB_SEARCH.into(), enabled.to_string());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::storage::{
        PersistedEnvVars, write_config_toml_json_to_codex_home, write_env_vars,
    };
    use infinity_model_provider::connection_settings::prepare_model_connection;
    use serde_json::json;

    fn preferences(model_id: &str) -> ModelConnectionPreferences {
        serde_json::from_value(json!({
            "modelId": model_id,
            "modelInventory": { "manual": [], "excluded": [], "order": [model_id] },
        }))
        .unwrap()
    }

    #[test]
    fn saves_and_removes_complete_connection_records() -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        let store = ModelConnections::open(home.path())?;
        let deepseek = "https://api.deepseek.com/";
        let custom = "https://example.test/v1?key=fixture-credential";
        store.save("deepseek", preferences("deepseek-flash"), Some(deepseek))?;
        store.save("custom", preferences("example-model"), Some(custom))?;

        let raw = std::fs::read_to_string(home.path().join(FILE_NAME))?;
        assert!(!raw.contains("example.test"));
        assert!(!raw.contains("fixture-credential"));
        let disk: serde_json::Value = serde_json::from_str(&raw)?;
        assert_eq!(disk["deepseek"]["preferences"]["modelId"], "deepseek-flash");
        assert_eq!(
            disk["deepseek"]["responses"]["codeModeTransport"],
            "function"
        );
        let reopened = ModelConnections::open(home.path())?;
        assert_eq!(
            reopened.code_mode_transport("deepseek", Some(deepseek)),
            CodeModeTransport::Function
        );
        assert_eq!(
            reopened.code_mode_transport("custom", Some(custom)),
            CodeModeTransport::Freeform
        );
        reopened.remove("deepseek")?;
        let disk: serde_json::Value =
            serde_json::from_slice(&std::fs::read(home.path().join(FILE_NAME))?)?;
        assert!(disk.get("deepseek").is_none());
        assert_eq!(disk["custom"]["preferences"]["modelId"], "example-model");
        assert_eq!(disk["custom"]["responses"]["codeModeTransport"], "freeform");
        Ok(())
    }

    #[test]
    fn keeps_an_explicit_format_for_the_same_endpoint_and_clears_it_for_messages()
    -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        let endpoint = "https://gateway.test/v1";
        std::fs::write(
            home.path().join(FILE_NAME),
            serde_json::to_vec(&json!({"custom": {
                "preferences": preferences("old"),
                "responses": {"endpointFingerprint": endpoint_fingerprint(endpoint), "codeModeTransport": "function"},
            }}))?,
        )?;
        let store = ModelConnections::open(home.path())?;
        store.save(
            "custom",
            preferences("updated"),
            Some("https://gateway.test/v1/"),
        )?;
        assert_eq!(
            store.code_mode_transport("custom", Some(endpoint)),
            CodeModeTransport::Function
        );
        assert_eq!(
            store.code_mode_transport("custom", Some("https://other.test/v1")),
            CodeModeTransport::Freeform
        );
        store.save("custom", preferences("messages-model"), None)?;
        let disk: serde_json::Value =
            serde_json::from_slice(&std::fs::read(home.path().join(FILE_NAME))?)?;
        assert_eq!(disk["custom"]["preferences"]["modelId"], "messages-model");
        assert!(disk["custom"].get("responses").is_none());
        Ok(())
    }

    #[test]
    fn failed_write_does_not_replace_the_active_record() -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        let store = ModelConnections::open(home.path())?;
        let endpoint = "https://api.deepseek.com/";
        let mut original = preferences("old");
        original.standalone_web_search = Some(false);
        store.save("deepseek", original, Some(endpoint))?;
        let path = home.path().join(FILE_NAME);
        std::fs::rename(&path, home.path().join("previous.json"))?;
        std::fs::create_dir(&path)?;
        let mut updated = preferences("new");
        updated.standalone_web_search = Some(true);
        assert!(store.save("deepseek", updated, None).is_err());
        assert_eq!(store.standalone_web_search("deepseek"), Some(false));
        assert!(
            store
                .records
                .read()
                .unwrap()
                .get("deepseek")
                .unwrap()
                .responses
                .is_some()
        );
        Ok(())
    }

    #[test]
    fn model_settings_round_trip_without_putting_preferences_in_the_environment()
    -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        let form = serde_json::from_value(json!({
            "providerId": "deepseek", "apiKey": "test-key",
            "baseUrl": "https://api.deepseek.com/", "modelId": "custom-model",
            "wireApi": "messages", "standaloneWebSearch": false,
            "modelInventory": {
                "manual": [{"id": "custom-model", "name": "Custom"}],
                "excluded": [], "order": ["custom-model"]
            }
        }))?;
        let prepared = prepare_model_connection(form).map_err(anyhow::Error::msg)?;
        write_env_vars(
            home.path(),
            &PersistedEnvVars::try_from(prepared.env_patch)?,
        )?;
        write_config_toml_json_to_codex_home(
            home.path(),
            &json!({"model_providers": {"deepseek": prepared.definition}}),
        )?;
        ModelConnections::open(home.path())?.save("deepseek", prepared.preferences, None)?;

        assert_eq!(
            read_env_vars(home.path())?.as_map(),
            &BTreeMap::from([("DEEPSEEK_API_KEY".into(), "test-key".into())])
        );
        let view = ModelConnections::open(home.path())?.load_settings()?;
        assert_eq!(view["DEEPSEEK_API_KEY"], "test-key");
        assert_eq!(view["DEEPSEEK_BASE_URL"], "https://api.deepseek.com/");
        assert_eq!(view["DEEPSEEK_WIRE_API"], "messages");
        assert_eq!(view["DEEPSEEK_MODEL_NAME"], "custom-model");
        assert_eq!(view[DEEPSEEK_STANDALONE_WEB_SEARCH], "false");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&view["DEEPSEEK_MODEL_LIST"])?["order"],
            json!(["custom-model"])
        );
        Ok(())
    }
}

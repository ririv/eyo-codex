//! Applies the connection's search preference to DeepSeek thread configuration.

use std::collections::HashMap;

use codex_app_server_protocol::JSONRPCRequest;
use codex_protocol::ThreadId;
use codex_thread_store::ReadThreadParams;
use serde_json::{Value, json};

use super::JsonRpcContext;

pub(super) const PROVIDER: &str = "deepseek";
const FEATURE: &str = "features.standalone_web_search";
const CAPABILITY: &str = "model_providers.deepseek.supports_standalone_web_search";

/// Supply thread-local overrides so the experimental feature doesn't reroute other providers.
pub(super) async fn prepare_request(ctx: &JsonRpcContext, request: &mut JSONRPCRequest) {
    let is_new = match request.method.as_str() {
        "thread/start" => true,
        "thread/resume" | "thread/fork" => false,
        _ => return,
    };
    let Some(params) = request.params.as_mut().and_then(Value::as_object_mut) else {
        return;
    };
    let explicit_provider = params
        .get("modelProvider")
        .and_then(Value::as_str)
        .or_else(|| {
            params
                .get("config")
                .and_then(|config| config.get("model_provider"))
                .and_then(Value::as_str)
        });
    let uses_deepseek = match explicit_provider {
        Some(provider) => provider == PROVIDER,
        None if is_new => ctx.config.model_provider_id == PROVIDER,
        None => {
            let Some(id) = params
                .get("threadId")
                .and_then(Value::as_str)
                .and_then(|id| ThreadId::from_string(id).ok())
            else {
                return;
            };
            if let Ok(thread) = ctx.thread_manager.get_thread(id).await {
                thread.config_snapshot().await.model_provider_id == PROVIDER
            } else {
                ctx.thread_store
                    .read_thread(ReadThreadParams {
                        thread_id: id,
                        include_archived: true,
                        include_history: false,
                    })
                    .await
                    .is_ok_and(|thread| thread.model_provider == PROVIDER)
            }
        }
    };
    if !uses_deepseek {
        return;
    }

    let Some(enabled) = ctx.jsonrpc_state.deepseek_search_rounds.responses_preference() else {
        return;
    };
    let config = params.entry("config").or_insert(Value::Null);
    if config.is_null() {
        *config = json!({});
    }
    if let Some(config) = config.as_object_mut() {
        for (key, value) in overrides(enabled) {
            config.entry(key).or_insert(value);
        }
    }
}

/// Provider switches go through the app-server control API instead of JSON-RPC ingress.
pub(super) fn for_provider_switch(
    provider: &str,
    enabled: Option<bool>,
) -> Option<HashMap<String, Value>> {
    if provider != PROVIDER {
        return None;
    }
    enabled.map(overrides)
}

pub(super) fn overrides(enabled: bool) -> HashMap<String, Value> {
    // 老连接可能从未写过供应商能力；默认值和显式关闭都要进入真实工具选择。
    HashMap::from([
        (FEATURE.to_owned(), json!(enabled)),
        (CAPABILITY.to_owned(), json!(enabled)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use codex_features::Feature;

    #[test]
    fn unset_responses_preference_defaults_on_and_messages_does_not_use_the_feature() {
        use infinity_model_provider::connection_settings::WireApi;
        let rounds = super::super::deepseek_search_rounds::SearchRounds::default();
        assert_eq!(rounds.responses_preference(), Some(true));
        rounds.set_connection(WireApi::Responses, false);
        assert_eq!(rounds.responses_preference(), Some(false));
        rounds.set_connection(WireApi::Messages, true);
        assert_eq!(rounds.responses_preference(), None);
    }

    #[tokio::test]
    async fn thread_overrides_reach_upstream_feature_and_provider_definition() -> anyhow::Result<()>
    {
        let home = tempfile::tempdir()?;
        std::fs::write(
            home.path().join("config.toml"),
            r#"
model_provider = "deepseek"
[model_providers.deepseek]
name = "DeepSeek"
base_url = "https://api.deepseek.com"
wire_api = "responses"
"#,
        )?;
        for enabled in [true, false] {
            let config = codex_core::config::ConfigBuilder::default()
                .codex_home(home.path().into())
                .cli_overrides(
                    overrides(enabled)
                        .into_iter()
                        .map(|(key, value)| (key, toml::Value::Boolean(value.as_bool().unwrap())))
                        .collect(),
                )
                .build()
                .await?;
            assert_eq!(
                config.features.enabled(Feature::StandaloneWebSearch),
                enabled
            );
            assert_eq!(
                config.model_provider.supports_standalone_web_search,
                enabled
            );
        }
        Ok(())
    }
}

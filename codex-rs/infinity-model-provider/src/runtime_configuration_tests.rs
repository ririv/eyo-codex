use super::*;
use codex_model_provider::WorkspaceRoutingContext;
use codex_protocol::error::CodexErrorDetails;

fn anthropic(base_url: Option<&str>) -> ModelProviderInfo {
    ModelProviderInfo {
        name: "custom".to_string(),
        wire_api: WireApi::AnthropicMessages,
        base_url: base_url.map(str::to_owned),
        ..ModelProviderInfo::default()
    }
}

#[test]
fn validates_catalog_and_endpoint_before_model_discovery() {
    let provider = anthropic(Some("https://example.invalid"));
    assert!(validate_model_configuration(&provider, "custom", true).is_ok());
    let error = validate_model_configuration(&provider, "custom", false).expect_err("缺少目录");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert!(error.to_string().contains("model_catalog_json"));
    let error =
        validate_model_configuration(&anthropic(None), "custom", true).expect_err("缺少地址");
    assert!(error.to_string().contains("base_url"));
}

#[test]
fn responses_keeps_upstream_defaults() {
    assert!(validate_model_configuration(&ModelProviderInfo::default(), "openai", false).is_ok());
}

#[test]
fn official_deepseek_messages_has_its_own_catalog_source() {
    let mut provider = anthropic(Some(crate::connection_settings::DEEPSEEK_MESSAGES_BASE_URL));
    provider.env_key = Some(crate::connection_settings::DEEPSEEK_API_KEY.to_owned());
    assert!(validate_model_configuration(&provider, "deepseek", false).is_ok());
    let provider = adapt_model_provider(create_model_provider(provider, None));
    let _manager = provider.models_manager_without_cache(None);
}

#[tokio::test]
async fn missing_endpoint_cannot_use_default_openai_route() {
    let provider = adapt_model_provider(create_model_provider(anthropic(None), None));
    let error = provider
        .api_provider()
        .await
        .expect_err("缺失 endpoint 必须失败");
    assert!(matches!(
        error.details(),
        CodexErrorDetails::InvalidRequest(_)
    ));
    let routing = WorkspaceRoutingContext::new("https://example.invalid".to_string());
    let error = provider
        .responses_api_provider(&routing)
        .await
        .expect_err("路由前必须校验 endpoint");
    assert!(matches!(
        error.details(),
        CodexErrorDetails::InvalidRequest(_)
    ));
}

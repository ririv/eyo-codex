use super::*;
use crate::runtime_provider::InfinityModelCatalogFactory;
use codex_model_provider::{ModelCatalogFactory, create_model_provider};
use codex_model_provider_info::WireApi;
use codex_models_manager::ModelOrigin;
use codex_models_manager::model_info::model_info_from_slug;

#[test]
fn identity_changes_self_references_without_renaming_models_or_tools() {
    let template = "You are Codex, an agent based on GPT-5.\nAs Codex, use Codex CLI.\nYour inner life as Codex: curious.";
    assert_eq!(
        product_instructions(template).as_deref(),
        Some(
            "You are Eyo, an agent based on GPT-5.\nAs Eyo, use Codex CLI.\nYour inner life as Eyo: curious."
        )
    );
    assert_eq!(product_instructions("Explain how Codex works."), None);
}

#[tokio::test]
async fn default_identity_applies_without_presets_but_explicit_instructions_win() {
    let catalog = catalog("https://example.org/v1", WireApi::Responses, None);
    let mut config = ModelsManagerConfig::default();
    let resolved = catalog.get_model_info("deepseek-pro", &config).await;
    let instructions = resolved
        .model
        .model_messages
        .as_ref()
        .unwrap()
        .instructions_template
        .as_deref()
        .unwrap();
    assert!(instructions.starts_with("You are Eyo,"));
    assert!(!instructions.contains("Codex CLI"));
    assert!(instructions.contains("Your capabilities:"));
    let custom = "You are Codex, a character in a story.";
    config.base_instructions = Some(custom.into());
    let resolved = catalog.get_model_info("deepseek-pro", &config).await;
    assert_eq!(
        resolved
            .model
            .model_messages
            .as_ref()
            .unwrap()
            .instructions_template
            .as_deref(),
        Some(custom)
    );
}

#[tokio::test]
async fn deepseek_offline_does_not_offer_bundled_openai_models() {
    let provider = create_model_provider(
        ModelProviderInfo {
            base_url: Some("https://api.deepseek.com/v1/".into()),
            env_key: Some("INFINITY_TEST_UNUSED_DEEPSEEK_KEY".into()),
            wire_api: WireApi::Responses,
            ..Default::default()
        },
        None,
    );
    let models = InfinityModelCatalogFactory(Default::default())
        .build(provider, None, false)
        .try_list_models()
        .unwrap();
    assert!(models.is_empty());
}

fn catalog(endpoint: &str, wire_api: WireApi, tool_mode: Option<ToolMode>) -> SharedModelsManager {
    let provider = create_model_provider(
        ModelProviderInfo {
            base_url: Some(endpoint.into()),
            wire_api,
            ..Default::default()
        },
        None,
    );
    let mut flash = model_info_from_slug("deepseek-flash");
    flash.tool_mode = tool_mode;
    let models = ModelsResponse {
        models: vec![flash, model_info_from_slug("deepseek-pro")],
    };
    InfinityModelCatalogFactory(Default::default()).build(provider, Some(models), false)
}

#[tokio::test]
async fn fills_only_the_target_models_missing_mode_without_replacing_its_origin() {
    let catalog = catalog("https://api.deepseek.com/v1/", WireApi::Responses, None);
    let config = ModelsManagerConfig::default();
    let flash = catalog.get_model_info("deepseek-flash", &config).await;
    assert_eq!(flash.model.tool_mode, Some(ToolMode::CodeMode));
    assert_eq!(flash.origin, ModelOrigin::ExplicitConfig);
    let pro = catalog.get_model_info("deepseek-pro", &config).await;
    assert_eq!(pro.model.tool_mode, None);
    // 不把 Infinity 的默认值写进底层目录或缓存。
    let remote = catalog.get_remote_models().await;
    assert_eq!(remote[0].tool_mode, None);
}

#[tokio::test]
async fn retains_an_explicit_model_mode() {
    let catalog = catalog(
        "https://api.deepseek.com",
        WireApi::Responses,
        Some(ToolMode::Direct),
    );
    let flash = catalog
        .get_model_info("deepseek-flash", &ModelsManagerConfig::default())
        .await;
    assert_eq!(flash.model.tool_mode, Some(ToolMode::Direct));
}

#[test]
fn only_official_deepseek_responses_has_the_preset() {
    for (endpoint, wire_api) in [
        (
            "https://api.deepseek.com/anthropic",
            WireApi::AnthropicMessages,
        ),
        ("https://api.deepseek.com", WireApi::AnthropicMessages),
        ("https://api.deepseek.com.example.org", WireApi::Responses),
        ("https://gateway.example.org/v1", WireApi::Responses),
    ] {
        assert!(
            for_provider(&ModelProviderInfo {
                base_url: Some(endpoint.into()),
                wire_api,
                ..Default::default()
            })
            .is_none()
        );
    }
}

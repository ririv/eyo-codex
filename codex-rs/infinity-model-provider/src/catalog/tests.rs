use super::*;
use codex_client::{HttpClientFactory, OutboundProxyPolicy};
use http::{HeaderMap, HeaderValue};
use serde_json::json;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn parse(
    value: serde_json::Value,
    adapter: CatalogAdapter,
) -> Result<Vec<CatalogModel>, CatalogError> {
    parse_model_catalog(value.to_string().as_bytes(), adapter)
}

fn model(effort: serde_json::Value) -> serde_json::Value {
    json!({"object":"list","data":[{
        "object":"model","id":"new-model-from-server","name":"New Model",
        "context_window":1048576,"input_modalities":["text","image"],"effort":effort,
    }]})
}

#[test]
fn reads_basic_models_without_guessing_reasoning() {
    let models = parse(
        json!({"object":"list","data":[{
            "object":"model","id":"future-model","created":10,"owned_by":"vendor",
        }]}),
        CatalogAdapter::OpenaiCompatible,
    )
    .unwrap();
    assert_eq!(models[0].model, "future-model");
    assert_eq!(models[0].reasoning, ReasoningCapability::Unknown);
}

#[test]
fn deepseek_declares_order_default_and_thinking_off() {
    let models = parse(
        model(json!({"supported_levels":["low","high","max"],"default_level":"high"})),
        CatalogAdapter::Deepseek,
    )
    .unwrap();
    assert_eq!(models[0].display_name, "New Model");
    assert_eq!(models[0].context_window, Some(1048576));
    let ReasoningCapability::Supported {
        options,
        default_effort,
        input_aliases,
    } = &models[0].reasoning
    else {
        panic!("expected declared reasoning");
    };
    assert_eq!(
        options
            .iter()
            .map(|option| option.reasoning_effort.as_str())
            .collect::<Vec<_>>(),
        vec!["none", "low", "high", "max"]
    );
    assert_eq!(default_effort.as_deref(), Some("high"));
    assert_eq!(
        input_aliases,
        &[
            ("minimal", "low"),
            ("medium", "high"),
            ("xhigh", "high"),
            ("ultra", "max"),
        ]
        .into_iter()
        .map(|(source, target)| (source.to_owned(), target.to_owned()))
        .collect()
    );
}

#[test]
fn undeclared_default_is_not_the_first_level() {
    let models = parse(
        model(json!({"supported_levels":["low","max"]})),
        CatalogAdapter::Deepseek,
    )
    .unwrap();
    assert!(matches!(
        models[0].reasoning,
        ReasoningCapability::Supported {
            default_effort: None,
            ..
        }
    ));
}

#[test]
fn missing_capability_and_explicit_empty_levels_are_distinct() {
    let missing = parse(
        json!({"object":"list","data":[{"object":"model","id":"new"}]}),
        CatalogAdapter::Deepseek,
    )
    .unwrap();
    assert_eq!(missing[0].reasoning, ReasoningCapability::Unknown);
    let unsupported = parse(
        model(json!({"supported_levels":[]})),
        CatalogAdapter::Deepseek,
    )
    .unwrap();
    assert_eq!(unsupported[0].reasoning, ReasoningCapability::Unsupported);
}

#[test]
fn compatible_catalog_reads_declared_levels_without_deepseek_protocol_rules() {
    let models = parse(
        model(json!({"supported_levels":["high"],"default_level":"high"})),
        CatalogAdapter::OpenaiCompatible,
    )
    .unwrap();
    assert_eq!(models[0].reasoning, declared(&["high"], Some("high")));
    assert_eq!(
        models[0].input_modalities,
        Some(vec!["text".into(), "image".into()])
    );
    let unknown = parse(json!({"object":"list","data":[{"object":"model","id":"vendor-model","name":{"unrelated":"extension"},"effort":42}]}), CatalogAdapter::OpenaiCompatible).unwrap();
    assert_eq!(unknown[0].display_name, "vendor-model");
    assert_eq!(unknown[0].reasoning, ReasoningCapability::Unknown);
}

#[test]
fn a_profile_can_declare_an_off_value_or_aliases_independently() {
    use super::reasoning_profiles::{FlatEffortField, ReasoningProfile};

    let fields = json!({
        "capabilities":{"reasoning":{"effort":["standard","deep"],
            "default":{"type":"effort","value":"standard"}}}
    });
    let off_only = ReasoningProfile {
        flat_effort_field: FlatEffortField::WithSupportedLevels,
        unlisted_off_value: Some("disabled"),
        toggle_off_value: None,
        input_aliases: &[],
    };
    assert_eq!(
        super::reasoning::read(&fields, off_only).unwrap(),
        declared(&["disabled", "standard", "deep"], Some("standard"))
    );

    let aliases_only = ReasoningProfile {
        flat_effort_field: FlatEffortField::WithSupportedLevels,
        unlisted_off_value: None,
        toggle_off_value: None,
        input_aliases: &[("high", "deep"), ("max", "unlimited")],
    };
    let mut expected = declared(&["standard", "deep"], Some("standard"));
    let ReasoningCapability::Supported { input_aliases, .. } = &mut expected else {
        unreachable!()
    };
    input_aliases.insert("high".into(), "deep".into());
    assert_eq!(
        super::reasoning::read(&fields, aliases_only).unwrap(),
        expected
    );
}

fn declared(levels: &[&str], default: Option<&str>) -> ReasoningCapability {
    ReasoningCapability::Supported {
        options: levels
            .iter()
            .map(|level| ReasoningOption {
                reasoning_effort: (*level).into(),
                description: String::new(),
            })
            .collect(),
        default_effort: default.map(str::to_owned),
        input_aliases: Default::default(),
    }
}

#[test]
fn opencode_and_compatible_catalogs_share_effort_and_image_metadata() {
    let catalog = json!({"object":"list","data":[
        {"object":"model","id":"deepseek-v4.1-flash","name":"DeepSeek V4.1 Flash","type":"chat",
         "modalities":{"input":["text","image/jpeg","image/png","image/gif","image/webp"],"output":["text"]},
         "capabilities":{"reasoning":{"supported":true,"effort":["low","high","max"]}}},
        {"object":"model","id":"deepseek-v4-pro","name":"DeepSeek V4 Pro","type":"chat",
         "modalities":{"input":["text"],"output":["image/png"]},
         "capabilities":{"reasoning":{"supported":true,"effort":["high","max"]}}},
        {"object":"model","id":"future","name":"Future",
         "capabilities":{"reasoning":{"supported":true,"effort":["none","custom","max"],
             "default":{"type":"effort","value":"max"}}}}
    ]});
    for adapter in [CatalogAdapter::OpencodeGo, CatalogAdapter::OpenaiCompatible] {
        let models = parse(catalog.clone(), adapter).unwrap();
        assert_eq!(models[0].reasoning, declared(&["low", "high", "max"], None));
        assert_eq!(
            models[0].input_modalities,
            Some(vec!["text".into(), "image".into()])
        );
        assert_eq!(models[1].reasoning, declared(&["high", "max"], None));
        assert_eq!(models[1].input_modalities, Some(vec!["text".into()]));
        assert_eq!(models[1].output_modalities, Some(vec!["image".into()]));
        assert_eq!(
            models[2].reasoning,
            declared(&["none", "custom", "max"], Some("max"))
        );
        assert_eq!(models[2].input_modalities, None);
    }
}

#[test]
fn reasoning_support_alone_does_not_declare_selectable_levels() {
    let models = parse(json!({"object":"list","data":[
        {"object":"model","id":"toggle","capabilities":{"reasoning":{"supported":true,"toggle":true}}},
        {"object":"model","id":"off","capabilities":{"reasoning":{"supported":false}}},
        {"object":"model","id":"single","capabilities":{"reasoning":{"effort":["max"]}},
         "input_modalities":["image","image/jpeg","application/pdf"]},
    ]}),CatalogAdapter::OpenaiCompatible).unwrap();
    assert_eq!(models[0].reasoning, ReasoningCapability::Unknown);
    assert_eq!(models[1].reasoning, ReasoningCapability::Unsupported);
    assert_eq!(models[2].reasoning, declared(&["max"], None));
    assert_eq!(
        models[2].input_modalities,
        Some(vec!["image".into(), "application/pdf".into()])
    );
}

#[test]
fn go_toggles_use_only_verified_responses_mappings() {
    let models = parse(json!({"object":"list","data":[
        {"object":"model","id":"qwen3.7-plus","name":"Qwen3.7 Plus","capabilities":{"reasoning":{"supported":true,"toggle":true}}},
        {"object":"model","id":"claude-haiku-5-5","name":"Claude Haiku 5.5","capabilities":{"reasoning":{"supported":true,"toggle":true,"effort":["low","high"]}}},
        {"object":"model","id":"minimax-m3","name":"MiniMax M3","capabilities":{"reasoning":{"supported":true,"toggle":true}}},
        {"object":"model","id":"qwen3.8-flash","name":"Qwen3.8 Flash","capabilities":{"reasoning":{"effort":["low","xhigh"]}}},
        {"object":"model","id":"gpt-6-luna","name":"GPT-6 Luna","capabilities":{"reasoning":{"effort":["none","low"]}}},
        {"object":"model","id":"other-toggle","name":"Other model","capabilities":{"reasoning":{"supported":true,"toggle":true}}}
    ]}), CatalogAdapter::OpencodeGo).unwrap();
    assert_eq!(
        models[0].reasoning,
        ReasoningCapability::Toggle {
            off_effort: "none".into()
        }
    );
    assert_eq!(
        models[1].reasoning,
        declared(&["none", "low", "high"], None)
    );
    assert_eq!(
        models[2].reasoning,
        ReasoningCapability::Toggle {
            off_effort: "none".into()
        }
    );
    assert_eq!(models[3].reasoning, declared(&["low", "xhigh"], None));
    assert_eq!(models[4].reasoning, declared(&["none", "low"], None));
    assert_eq!(models[5].reasoning, ReasoningCapability::Unknown);
}

#[test]
fn rejects_invalid_external_metadata_and_duplicate_models() {
    for effort in [
        json!({"supported_levels":["high","high"]}),
        json!({"supported_levels":["low"],"default_level":"max"}),
        json!({"supported_levels":["none"]}),
    ] {
        assert!(parse(model(effort), CatalogAdapter::Deepseek).is_err());
    }
    assert!(parse(json!({"object":"list","data":[{"object":"model","id":"a"},{"object":"model","id":"a"}]}), CatalogAdapter::Deepseek).is_err());
}

#[tokio::test]
async fn fetches_configured_path_and_authentication_without_inference() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/custom/v1/models"))
        .and(header("authorization", "Bearer test-only-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"object":"list","data":[{"object":"model","id":"actual-server-model"}]}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    let factory = HttpClientFactory::new(OutboundProxyPolicy::ReqwestDefault);
    let mut headers = HeaderMap::new();
    headers.insert(
        http::header::AUTHORIZATION,
        HeaderValue::from_static("Bearer test-only-key"),
    );
    let models = fetch_model_catalog(
        &factory,
        &format!("{}/custom/v1/", server.uri()),
        headers,
        CatalogAdapter::OpenaiCompatible,
    )
    .await
    .unwrap();
    assert_eq!(models[0].model, "actual-server-model");
}

#[tokio::test]
async fn rejects_redirects_and_does_not_return_external_error_bodies() {
    let server = MockServer::start().await;
    Mock::given(path("/models"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", "/elsewhere")
                .set_body_string("secret-reflected-body"),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/elsewhere"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let factory = HttpClientFactory::new(OutboundProxyPolicy::ReqwestDefault);
    let error = fetch_model_catalog(
        &factory,
        &server.uri(),
        HeaderMap::new(),
        CatalogAdapter::OpenaiCompatible,
    )
    .await
    .unwrap_err();
    assert_eq!(error.to_string(), "model catalog request failed (HTTP 302)");
}

#[tokio::test]
async fn bounds_successful_response_bytes() {
    let server = MockServer::start().await;
    Mock::given(path("/models"))
        .respond_with(ResponseTemplate::new(200).set_body_string("x".repeat(1024 * 1024 + 1)))
        .mount(&server)
        .await;
    let error = fetch_model_catalog(
        &HttpClientFactory::new(OutboundProxyPolicy::ReqwestDefault),
        &server.uri(),
        HeaderMap::new(),
        CatalogAdapter::OpenaiCompatible,
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("exceeds 1 MiB"));
}

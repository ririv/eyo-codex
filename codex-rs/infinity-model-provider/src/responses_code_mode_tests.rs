use super::*;
use codex_tools::{FreeformTool, FreeformToolFormat};
use serde_json::json;

const SCRIPT_INSTRUCTIONS: &str = "\
- Runs raw JavaScript -- no Node, no file system, no network access, no console.\n\
- Accepts raw JavaScript source text, not JSON, quoted strings, or markdown code fences.\n\
- You may optionally start the tool input with a first-line pragma.\n\
- Existing script instructions";

fn spec(base_url: &str, wire_api: WireApi) -> ToolSpec {
    let provider = ModelProviderInfo {
        base_url: Some(base_url.into()),
        wire_api,
        ..Default::default()
    };
    exec_tool_spec(
        responses_endpoint(&provider)
            .map(responses_preset)
            .unwrap_or_default(),
        "exec",
        SCRIPT_INSTRUCTIONS.into(),
        |description| {
            ToolSpec::Freeform(FreeformTool {
                name: "exec".into(),
                description,
                defer_loading: None,
                format: FreeformToolFormat {
                    r#type: "text".into(),
                    syntax: String::new(),
                    definition: String::new(),
                },
            })
        },
    )
}

#[test]
fn official_deepseek_responses_declares_javascript_as_a_function_argument() {
    for base_url in ["https://api.deepseek.com", "https://api.deepseek.com/v1/"] {
        let tool = serde_json::to_value(spec(base_url, WireApi::Responses)).unwrap();
        assert_eq!(tool["type"], "function");
        assert_eq!(tool["name"], "exec");
        assert_eq!(tool["parameters"]["required"], json!(["code"]));
        assert_eq!(tool["parameters"]["properties"]["code"]["type"], "string");
        let description = tool["description"].as_str().unwrap();
        assert!(description.contains(r#"{"code":"text(1 + 1)"}"#));
        assert!(description.contains("start the `code` string with a first-line pragma"));
        assert!(!description.contains("Accepts raw JavaScript source text"));
        assert!(!description.contains("start the tool input"));
        assert!(description.ends_with("Existing script instructions"));
    }
}

#[test]
fn other_connections_keep_the_existing_tool_spec() {
    for (base_url, wire_api) in [
        ("https://api.openai.com/v1", WireApi::Responses),
        ("https://api.deepseek.com.example.org", WireApi::Responses),
        ("https://api.deepseek.com", WireApi::AnthropicMessages),
    ] {
        let ToolSpec::Freeform(tool) = spec(base_url, wire_api) else {
            panic!("非 DeepSeek Responses 不应改变自由文本工具");
        };
        assert_eq!(tool.description, SCRIPT_INSTRUCTIONS);
    }
}

#[test]
fn function_arguments_preserve_pragma_and_source_bytes() {
    let source = "// @exec: {\"yield_time_ms\": 1000}\ntext(\"第一行\\n第二行\");";
    let arguments = json!({"code": source}).to_string();
    assert_eq!(decode_exec_source(&arguments).unwrap(), source);
    assert!(decode_exec_source(r#"{"code": 123}"#).is_err());
}

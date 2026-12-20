//! Responses 工具声明与参数封装，不参与脚本执行和审批。

use codex_model_provider_info::{ModelProviderInfo, WireApi};
use codex_tools::{AdditionalProperties, JsonSchema, ResponsesApiTool, ToolSpec};
use serde::{Deserialize, Serialize};

/// The wire form of Code Mode's entry, independent of feature enablement.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CodeModeTransport {
    #[default]
    Freeform,
    Function,
}

/// Returns the configured endpoint only for Responses providers.
pub fn responses_endpoint(provider: &ModelProviderInfo) -> Option<&str> {
    match provider.wire_api {
        WireApi::Responses => provider.base_url.as_deref(),
        WireApi::AnthropicMessages => None,
    }
}

/// Returns the built-in transport preset for a Responses endpoint.
pub fn responses_preset(base_url: &str) -> CodeModeTransport {
    if is_official_deepseek_endpoint(base_url) {
        // 官方 Responses 的 custom 工具只接受 apply_patch。
        CodeModeTransport::Function
    } else {
        CodeModeTransport::Freeform
    }
}

pub(crate) fn is_official_deepseek_endpoint(base_url: &str) -> bool {
    matches!(
        base_url.trim_end_matches('/'),
        "https://api.deepseek.com" | "https://api.deepseek.com/v1"
    )
}

pub fn exec_tool_spec(
    transport: CodeModeTransport,
    name: &str,
    description: String,
    freeform: impl FnOnce(String) -> ToolSpec,
) -> ToolSpec {
    match transport {
        CodeModeTransport::Function => function_exec_tool(name, &description),
        CodeModeTransport::Freeform => freeform(description),
    }
}

fn function_exec_tool(name: &str, description: &str) -> ToolSpec {
    // 上游说明面向自由文本工具；这里只改参数边界措辞，保留脚本能力和工具目录。
    let description = description
        .replace("Runs raw JavaScript --", "Runs the JavaScript in `code` --")
        .replace(
            "Accepts raw JavaScript source text, not JSON, quoted strings, or markdown code fences.",
            "The `code` string must contain JavaScript source, with no Markdown fences or nested JSON arguments.",
        )
        .replace("start the tool input with", "start the `code` string with")
        .replace("a `custom_tool_call_output`", "a tool output");
    ToolSpec::Function(ResponsesApiTool {
        name: name.to_owned(),
        description: format!(
            "Send exactly one top-level string field named `code`. \
             For example, the complete function arguments are {{\"code\":\"text(1 + 1)\"}}. \
             Do not wrap that object or serialize it into another field.\n\n\
             {description}"
        ),
        strict: true,
        defer_loading: None,
        parameters: JsonSchema::object(
            [(
                "code".to_owned(),
                JsonSchema::string(Some(
                    "JavaScript source code, without Markdown fences.".into(),
                )),
            )]
            .into(),
            Some(vec!["code".to_owned()]),
            Some(AdditionalProperties::Boolean(false)),
        ),
        output_schema: None,
    })
}

#[derive(Deserialize)]
struct ExecArguments {
    code: String,
}

/// Unwraps the function arguments without interpreting or modifying the source.
pub fn decode_exec_source(arguments: &str) -> Result<String, serde_json::Error> {
    serde_json::from_str::<ExecArguments>(arguments).map(|args| args.code)
}

#[cfg(test)]
#[path = "responses_code_mode_tests.rs"]
mod tests;

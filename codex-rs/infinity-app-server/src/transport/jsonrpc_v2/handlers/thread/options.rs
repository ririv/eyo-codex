use crate::domain::android_private_path;
use crate::transport::jsonrpc_v2::INTERNAL_ERROR_CODE;
use crate::transport::jsonrpc_v2::INVALID_PARAMS_ERROR_CODE;
use crate::transport::jsonrpc_v2::JsonRpcContext;
use codex_app_server_protocol as v2;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_core::ThreadConfigSnapshot;
use codex_protocol::ThreadId;
use serde_json::Value as JsonValue;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

pub(crate) async fn fetch_thread_snapshot(
    thread_manager: Arc<codex_core::ThreadManager>,
    thread_id: ThreadId,
) -> Result<ThreadConfigSnapshot, String> {
    let thread = thread_manager
        .get_thread(thread_id)
        .await
        .map_err(|err| err.to_string())?;
    Ok(thread.config_snapshot().await)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_session_options(
    model: Option<String>,
    model_provider: Option<String>,
    service_tier: Option<Option<String>>,
    approval_policy: Option<v2::AskForApproval>,
    approvals_reviewer: Option<v2::ApprovalsReviewer>,
    sandbox: Option<v2::SandboxMode>,
    config: Option<HashMap<String, JsonValue>>,
    base_instructions: Option<String>,
    developer_instructions: Option<String>,
    ephemeral: Option<bool>,
    dynamic_tools: Option<Vec<v2::DynamicToolSpec>>,
    history_mode: Option<v2::ThreadHistoryMode>,
) -> Result<crate::session_options::SessionOptions, JSONRPCErrorError> {
    let config_overrides = config
        .map(json_config_overrides)
        .transpose()?
        .unwrap_or_default();

    Ok(crate::session_options::SessionOptions {
        config_overrides,
        dynamic_tools: dynamic_tools.unwrap_or_default(),
        history_mode: history_mode.map(Into::into),
        harness_overrides: Some(crate::session_options::SessionHarnessOverrides {
            model,
            model_provider,
            service_tier,
            cwd: None,
            approval_policy: approval_policy.map(v2::AskForApproval::to_core),
            approvals_reviewer: approvals_reviewer.map(v2::ApprovalsReviewer::to_core),
            sandbox_mode: sandbox.map(v2::SandboxMode::to_core),
            base_instructions,
            developer_instructions,
            ephemeral,
            ..Default::default()
        }),
        extra: None,
    })
}

fn json_config_overrides(
    overrides: HashMap<String, JsonValue>,
) -> Result<Vec<String>, JSONRPCErrorError> {
    overrides
        .into_iter()
        .map(|(key, value)| {
            let rendered = json_to_toml_inline(&value).map_err(|err| JSONRPCErrorError {
                code: INVALID_PARAMS_ERROR_CODE,
                message: err,
                data: None,
            })?;
            Ok(format!("{}={rendered}", format_toml_key(&key)))
        })
        .collect()
}

fn json_to_toml_inline(value: &JsonValue) -> Result<String, String> {
    match value {
        JsonValue::Null => Ok("null".to_string()),
        JsonValue::Bool(value) => Ok(value.to_string()),
        JsonValue::Number(value) => Ok(value.to_string()),
        JsonValue::String(value) => Ok(toml::Value::String(value.clone()).to_string()),
        JsonValue::Array(values) => {
            let parts = values
                .iter()
                .map(json_to_toml_inline)
                .collect::<Result<Vec<_>, _>>()?;
            Ok(format!("[{}]", parts.join(", ")))
        }
        JsonValue::Object(values) => {
            let mut parts = Vec::with_capacity(values.len());
            for (key, value) in values {
                let rendered = json_to_toml_inline(value)?;
                parts.push(format!("{} = {rendered}", format_toml_key(key)));
            }
            Ok(format!("{{ {} }}", parts.join(", ")))
        }
    }
}

fn format_toml_key(key: &str) -> String {
    if key
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    {
        key.to_string()
    } else {
        toml::Value::String(key.to_string()).to_string()
    }
}

pub(crate) fn resolve_work_dir(
    ctx: &JsonRpcContext,
    cwd: Option<&str>,
) -> Result<PathBuf, JSONRPCErrorError> {
    if let Some(cwd) = cwd {
        return Ok(android_private_path::normalize_for_current_app(
            PathBuf::from(cwd).as_path(),
            ctx.codex_home.as_path(),
        ));
    }

    crate::domain::workspace::get_or_create_default_workspace(ctx.codex_home.as_path())
        .map(|path| {
            android_private_path::normalize_for_current_app(
                path.as_path(),
                ctx.codex_home.as_path(),
            )
        })
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("Failed to create default workspace: {err}"),
            data: None,
        })
}

#[cfg(test)]
mod tests {
    use super::build_session_options;
    use codex_app_server_protocol as v2;
    use codex_protocol::protocol::ThreadHistoryMode;

    #[test]
    fn session_options_keep_requested_paginated_history_mode() {
        let options = build_session_options(
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(v2::ThreadHistoryMode::Paginated),
        )
        .expect("build session options");

        assert_eq!(options.history_mode, Some(ThreadHistoryMode::Paginated));
    }
}

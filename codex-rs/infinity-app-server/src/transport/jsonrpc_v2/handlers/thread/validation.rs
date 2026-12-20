use crate::transport::jsonrpc_v2::INVALID_PARAMS_ERROR_CODE;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_app_server_protocol::ThreadStartParams;

/// 停用实现不冒充支持未接线的标准参数；必须在创建线程之前拒绝。
pub(super) fn validate_start_params(params: &ThreadStartParams) -> Result<(), JSONRPCErrorError> {
    // 穷尽解构：上游新增字段时必须重新核对，不能继续静默忽略。
    let ThreadStartParams {
        model: _,
        model_provider: _,
        allow_provider_model_fallback,
        service_tier: _,
        cwd: _,
        runtime_workspace_roots,
        approval_policy: _,
        approvals_reviewer: _,
        sandbox: _,
        permissions,
        config: _,
        service_name,
        base_instructions: _,
        developer_instructions: _,
        personality: _,
        multi_agent_mode: _,
        ephemeral: _,
        history_mode: _,
        session_start_source,
        thread_source,
        project_id,
        daybreak_enabled,
        environments,
        dynamic_tools: _,
        selected_capability_roots,
        mock_experimental_field: _,
        experimental_raw_events: _,
    } = params;
    let unsupported = [
        ("allowProviderModelFallback", *allow_provider_model_fallback),
        ("runtimeWorkspaceRoots", runtime_workspace_roots.is_some()),
        ("permissions", permissions.is_some()),
        ("environments", environments.is_some()),
        (
            "selectedCapabilityRoots",
            selected_capability_roots.is_some(),
        ),
        ("serviceName", service_name.is_some()),
        ("sessionStartSource", session_start_source.is_some()),
        ("threadSource", thread_source.is_some()),
        ("projectId", project_id.is_some()),
        ("daybreakEnabled", daybreak_enabled.is_some()),
    ]
    .into_iter()
    .find_map(|(name, present)| present.then_some(name));
    match unsupported {
        Some(name) => Err(JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!(
                "thread/start.{name} is not supported by the retired infinity-app-server"
            ),
            data: None,
        }),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn supported_start_params_are_accepted() {
        let params = serde_json::from_value(json!({"model":"model","cwd":"/workspace"})).unwrap();
        assert!(validate_start_params(&params).is_ok());
    }

    #[test]
    fn explicitly_requested_unsupported_start_options_are_not_silently_ignored() {
        for (name, value) in [
            ("permissions", json!("workspace-write")),
            ("runtimeWorkspaceRoots", json!([])),
            ("environments", json!([])),
            ("selectedCapabilityRoots", json!([])),
            ("allowProviderModelFallback", json!(true)),
            ("serviceName", json!("service")),
            ("projectId", json!("project")),
            ("daybreakEnabled", json!(false)),
        ] {
            let params = serde_json::from_value(json!({(name):value})).unwrap();
            let error = validate_start_params(&params).unwrap_err();
            assert_eq!(error.code, INVALID_PARAMS_ERROR_CODE);
            assert!(error.message.contains(name), "{error:?}");
        }
    }
}

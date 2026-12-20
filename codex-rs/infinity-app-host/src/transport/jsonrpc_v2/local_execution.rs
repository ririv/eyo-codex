//! Composes already-connected execution targets on the same device.

use std::collections::BTreeSet;

use codex_app_server_protocol::{JSONRPCErrorError, JSONRPCRequest, TurnEnvironmentParams};
use codex_core::{CodexThread, CodexThreadSettingsOverrides};
use codex_exec_server::{EnvironmentManager, EnvironmentObservedStatus, LOCAL_ENVIRONMENT_ID};
use codex_protocol::protocol::{
    EnvironmentConfigState, TurnEnvironmentRequest, TurnEnvironmentRequests,
};
use codex_utils_path_uri::LegacyAppPathString;
use infinity_execution_environments::{Catalog, PlatformProviders};
use serde_json::Value;

use super::{JsonRpcContext, project_workspaces::error};

pub(crate) async fn platform_ids(catalog: &Catalog) -> Result<BTreeSet<String>, String> {
    let providers = catalog
        .platform_providers()
        .await
        .map_err(|err| err.to_string())?;
    Ok(match providers {
        PlatformProviders::Unsupported => BTreeSet::new(),
        PlatformProviders::Available { providers } => providers
            .into_iter()
            .map(|item| item.environment_id)
            .collect(),
    })
}

pub(crate) fn is_same_device(id: &str, providers: &BTreeSet<String>) -> bool {
    id == LOCAL_ENVIRONMENT_ID || providers.contains(id)
}

pub(crate) fn require_only_local<'a>(
    environment_ids: impl IntoIterator<Item = &'a str>,
    providers: &BTreeSet<String>,
) -> Result<(), String> {
    let mut ids = environment_ids.into_iter().peekable();
    if ids.peek().is_none() {
        return Err("当前轮没有执行环境，不能使用本机专用工具".into());
    }
    if !ids.all(|id| is_same_device(id, providers)) {
        return Err("此工具只能用于当前设备上的执行目标".into());
    }
    Ok(())
}

pub(crate) async fn secondary_targets(
    catalog: &Catalog,
    manager: &EnvironmentManager,
    selected: &[&str],
) -> Result<Vec<TurnEnvironmentRequest>, String> {
    if selected.is_empty() || selected.iter().any(|id| id.starts_with("ssh:")) {
        return Ok(Vec::new());
    }
    let providers = platform_ids(catalog).await?;
    if !selected.iter().all(|id| is_same_device(id, &providers)) {
        return Ok(Vec::new());
    }
    additional_targets(manager, selected, providers).await
}

pub(crate) async fn additional_targets(
    manager: &EnvironmentManager,
    selected: &[&str],
    mut providers: BTreeSet<String>,
) -> Result<Vec<TurnEnvironmentRequest>, String> {
    providers.insert(LOCAL_ENVIRONMENT_ID.to_owned());
    let mut targets = Vec::new();
    for id in providers {
        if selected.contains(&id.as_str())
            || manager.get_environment_status(&id).await != Some(EnvironmentObservedStatus::Ready)
        {
            continue;
        }
        let environment = manager
            .get_environment(&id)
            .ok_or_else(|| format!("已连接的执行器已注销：{id}"))?;
        let cwd = environment
            .force_info()
            .await
            .map_err(|err| err.to_string())?
            .cwd
            .ok_or_else(|| format!("执行器未提供自己的工作目录：{id}"))?;
        targets.push(TurnEnvironmentRequest {
            environment_id: id,
            workspace_roots: vec![cwd.clone()],
            cwd,
            config: EnvironmentConfigState::FromThread,
        });
    }
    Ok(targets)
}

fn wire(request: TurnEnvironmentRequest) -> TurnEnvironmentParams {
    let native = |path: codex_utils_path_uri::PathUri| {
        LegacyAppPathString::from_string(&path.inferred_native_path_string())
    };
    TurnEnvironmentParams {
        environment_id: request.environment_id,
        cwd: native(request.cwd),
        runtime_workspace_roots: Some(request.workspace_roots.into_iter().map(native).collect()),
    }
}

pub(crate) async fn prepare_request(
    ctx: &JsonRpcContext,
    request: &mut JSONRPCRequest,
    thread: Option<&CodexThread>,
) -> Result<(), JSONRPCErrorError> {
    if matches!(
        request.method.as_str(),
        "thread/queue/start" | "thread/queue/add"
    ) {
        if let Some(thread) = thread {
            refresh_thread(
                &ctx.jsonrpc_state,
                &ctx.thread_manager.environment_manager(),
                thread,
            )
            .await
            .map_err(error)?;
        }
        return Ok(());
    }
    let Some(params) = request.params.as_mut().and_then(Value::as_object_mut) else {
        return Ok(());
    };
    let mut targets: Vec<TurnEnvironmentParams> = match params.get("environments") {
        Some(value) if !value.is_null() => serde_json::from_value(value.clone()).map_err(error)?,
        _ => {
            let Some(thread) = thread else { return Ok(()) };
            thread
                .environment_selections()
                .await
                .into_iter()
                .map(|item| {
                    wire(TurnEnvironmentRequest {
                        environment_id: item.environment_id,
                        cwd: item.cwd,
                        workspace_roots: item.workspace_roots,
                        config: item.config,
                    })
                })
                .collect()
        }
    };
    let ids: Vec<_> = targets
        .iter()
        .map(|item| item.environment_id.as_str())
        .collect();
    let secondary = secondary_targets(
        &ctx.jsonrpc_state.execution_catalog,
        &ctx.thread_manager.environment_manager(),
        &ids,
    )
    .await
    .map_err(error)?;
    if !secondary.is_empty() {
        targets.extend(secondary.into_iter().map(wire));
        params.insert(
            "environments".into(),
            serde_json::to_value(targets).map_err(error)?,
        );
    }
    Ok(())
}

pub(crate) async fn refresh_thread(
    state: &super::JsonRpcState,
    manager: &EnvironmentManager,
    thread: &CodexThread,
) -> Result<(), String> {
    let snapshot = thread.config_snapshot().await;
    let selections = snapshot.environment_selections();
    let Some(primary) = selections.first() else {
        return Ok(());
    };
    if selections
        .iter()
        .any(|item| item.environment_id.starts_with("ssh:"))
    {
        return Ok(());
    }
    let providers = platform_ids(&state.execution_catalog).await?;
    if !selections
        .iter()
        .all(|item| is_same_device(&item.environment_id, &providers))
    {
        return Ok(());
    }
    // 排队从线程配置启动；每次按主目标重新收集，移除已经断开的附属执行器。
    let secondary = additional_targets(manager, &[&primary.environment_id], providers).await?;
    if secondary.len() + 1 == selections.len()
        && secondary
            .iter()
            .zip(&selections[1..])
            .all(|(next, current)| {
                next.environment_id == current.environment_id
                    && next.cwd == current.cwd
                    && next.workspace_roots == current.workspace_roots
            })
    {
        return Ok(());
    }
    let mut targets = vec![TurnEnvironmentRequest {
        environment_id: primary.environment_id.clone(),
        cwd: primary.cwd.clone(),
        workspace_roots: primary.workspace_roots.clone(),
        config: primary.config.clone(),
    }];
    targets.extend(secondary);
    thread
        .restore_thread_settings(CodexThreadSettingsOverrides {
            environments: Some(TurnEnvironmentRequests::new(
                snapshot.cwd().clone(),
                targets,
            )),
            ..Default::default()
        })
        .await
        .map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use codex_exec_server::ComposedRemoteEnvironment;
    use codex_utils_path_uri::PathUri;
    use infinity_execution_environments::{DiscoveryMode, PlatformDiscovery, ProviderCandidate};
    use std::sync::Arc;

    use super::*;

    struct Phone;

    impl PlatformDiscovery for Phone {
        fn discover(&self) -> Result<Vec<ProviderCandidate>, String> {
            Ok(["local:termux", "local:runtime:offline"]
                .into_iter()
                .map(|id| ProviderCandidate {
                    id: id.to_owned(),
                    environment_id: id.to_owned(),
                    display_name: id.to_owned(),
                })
                .collect())
        }
    }

    #[tokio::test]
    async fn only_connected_same_device_targets_are_added_with_their_own_cwd() -> anyhow::Result<()>
    {
        let catalog = Catalog::new(DiscoveryMode::Native);
        catalog.attach_platform(Arc::new(Phone))?;
        let manager = EnvironmentManager::default_for_tests();
        let local = manager.try_local_environment().unwrap();
        let termux_home = PathUri::parse("file:///termux/home")?;
        let mut info = local.force_info().await?;
        info.cwd = Some(termux_home.clone());
        let environment = || ComposedRemoteEnvironment {
            info: info.clone(),
            exec_backend: local.get_exec_backend(),
            filesystem: local.get_filesystem(),
            http_client: local.get_http_client(),
        };
        manager.upsert_composed_remote_environment("local:termux".to_owned(), environment())?;
        manager.upsert_composed_remote_environment("ssh:remote".to_owned(), environment())?;
        let targets = secondary_targets(&catalog, &manager, &[LOCAL_ENVIRONMENT_ID])
            .await
            .map_err(anyhow::Error::msg)?;
        let [termux] = targets.as_slice() else {
            panic!("预期只有已连接的 Termux")
        };
        assert_eq!(termux.environment_id, "local:termux");
        assert_eq!(termux.cwd, termux_home);
        assert_eq!(termux.workspace_roots, [termux_home]);
        assert!(
            secondary_targets(&catalog, &manager, &["ssh:remote"])
                .await
                .map_err(anyhow::Error::msg)?
                .is_empty()
        );
        Ok(())
    }
}

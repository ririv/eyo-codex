//! 发布当前轮的执行环境变更。

use crate::transport::jsonrpc_v2::local_execution;
use codex_exec_server::{EnvironmentManager, LOCAL_ENVIRONMENT_ID};
use codex_protocol::protocol::{
    EnvironmentConfigState, Op, TurnEnvironmentRequest, TurnEnvironmentSelection,
    TurnSettingsUpdate, TurnSettingsUpdateOutcome,
};
use codex_utils_path_uri::PathUri;
use infinity_execution_environments::Catalog;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BindingChange {
    Device,
    DefaultExecutor,
}

pub(crate) struct BindingPlan {
    pub(crate) change: BindingChange,
    primary: TurnEnvironmentRequest,
    secondary: Vec<TurnEnvironmentRequest>,
}

impl BindingPlan {
    pub(crate) fn cwd(&self) -> &PathUri {
        &self.primary.cwd
    }
}

fn owned_selection(selection: TurnEnvironmentSelection) -> TurnEnvironmentRequest {
    TurnEnvironmentRequest {
        environment_id: selection.environment_id,
        cwd: selection.cwd,
        workspace_roots: selection.workspace_roots,
        config: selection.config,
    }
}

fn choose_primary(
    environment_id: String,
    cwd: PathUri,
    existing: &mut Vec<TurnEnvironmentRequest>,
) -> TurnEnvironmentRequest {
    if let Some(index) = existing
        .iter()
        .position(|item| item.environment_id == environment_id)
    {
        return existing.remove(index);
    }
    TurnEnvironmentRequest {
        environment_id,
        workspace_roots: vec![cwd.clone()],
        cwd,
        config: EnvironmentConfigState::FromThread,
    }
}

pub(crate) async fn prepare_binding(
    catalog: &Catalog,
    manager: &EnvironmentManager,
    current: Vec<TurnEnvironmentSelection>,
    environment_id: String,
    cwd: PathUri,
) -> Result<BindingPlan, String> {
    if environment_id.starts_with("ssh:") {
        return Ok(BindingPlan {
            change: BindingChange::Device,
            primary: choose_primary(environment_id, cwd, &mut Vec::new()),
            secondary: Vec::new(),
        });
    }
    let providers = local_execution::platform_ids(catalog).await?;
    if !local_execution::is_same_device(&environment_id, &providers) {
        return Err("目标不是当前设备已登记的执行器".into());
    }
    let same_device = local_execution::require_only_local(
        current.iter().map(|item| item.environment_id.as_str()),
        &providers,
    )
    .is_ok();
    if !same_device && environment_id != LOCAL_ENVIRONMENT_ID {
        return Err("请先切回本机，再选择本机执行器".into());
    }
    let mut secondary: Vec<_> = if same_device {
        current.into_iter().map(owned_selection).collect()
    } else {
        Vec::new()
    };
    let primary = choose_primary(environment_id, cwd, &mut secondary);
    let selected: Vec<_> = std::iter::once(primary.environment_id.as_str())
        .chain(secondary.iter().map(|item| item.environment_id.as_str()))
        .collect();
    secondary.extend(local_execution::additional_targets(manager, &selected, providers).await?);
    Ok(BindingPlan {
        change: if same_device {
            BindingChange::DefaultExecutor
        } else {
            BindingChange::Device
        },
        primary,
        secondary,
    })
}

pub(crate) async fn apply_binding(
    thread: &codex_core::CodexThread,
    turn_id: String,
    plan: BindingPlan,
) -> Result<(), String> {
    let mut requests = vec![plan.primary];
    requests.extend(plan.secondary);
    let (reply, outcome) = tokio::sync::oneshot::channel();
    thread
        .submit(Op::TurnSettings {
            turn_id,
            update: TurnSettingsUpdate {
                environments: Some(requests),
                ..Default::default()
            },
            reply,
        })
        .await
        .map_err(|error| error.to_string())?;
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(30), outcome)
        .await
        .map_err(|_| "发布执行环境超时，不能确认切换已生效".to_owned())?
        .map_err(|error| error.to_string())?;
    match outcome {
        TurnSettingsUpdateOutcome::Applied => Ok(()),
        TurnSettingsUpdateOutcome::TargetUnavailable => {
            Err("发起切换的运行轮已结束，未切换执行环境".to_owned())
        }
        TurnSettingsUpdateOutcome::Rejected { reason } => Err(reason),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use infinity_execution_environments::{DiscoveryMode, PlatformDiscovery, ProviderCandidate};
    use local_execution::require_only_local;
    use std::collections::BTreeSet;
    use std::sync::Arc;

    #[test]
    fn device_tools_accept_verified_local_executors_but_not_remotes_or_unknown_ids() {
        let local = codex_exec_server::LOCAL_ENVIRONMENT_ID;
        let verified = BTreeSet::from(["local:termux".to_owned()]);
        assert!(require_only_local([local], &verified).is_ok());
        assert!(require_only_local([local, "local:termux"], &verified).is_ok());
        assert!(require_only_local(["local:termux"], &verified).is_ok());
        assert!(require_only_local(["ssh:demo"], &verified).is_err());
        assert!(require_only_local([local, "ssh:demo"], &verified).is_err());
        assert!(require_only_local([local, "android:unknown"], &verified).is_err());
        assert!(require_only_local([], &verified).is_err());
    }

    #[tokio::test]
    async fn switching_back_from_ssh_is_a_device_change() -> anyhow::Result<()> {
        let cwd = PathUri::parse("file:///remote/project")?;
        let current = vec![TurnEnvironmentSelection::new(
            TurnEnvironmentRequest {
                environment_id: "ssh:demo".to_owned(),
                cwd,
                config: EnvironmentConfigState::FromThread,
                workspace_roots: Vec::new(),
            },
            &[],
        )];
        let plan = prepare_binding(
            &Catalog::new(DiscoveryMode::Unsupported),
            &EnvironmentManager::default_for_tests(),
            current,
            LOCAL_ENVIRONMENT_ID.to_owned(),
            PathUri::parse("file:///local/project")?,
        )
        .await
        .map_err(anyhow::Error::msg)?;
        assert_eq!(plan.change, BindingChange::Device);
        assert_eq!(plan.primary.environment_id, LOCAL_ENVIRONMENT_ID);
        Ok(())
    }

    #[tokio::test]
    async fn local_default_switch_keeps_both_executors_and_their_workspace_roots()
    -> anyhow::Result<()> {
        struct Phone;
        impl PlatformDiscovery for Phone {
            fn discover(&self) -> Result<Vec<ProviderCandidate>, String> {
                Ok([
                    ("local:termux", "Termux"),
                    (crate::adapters::android_shell::ID, "Android Shell"),
                ]
                .into_iter()
                .map(|(id, display_name)| ProviderCandidate {
                    id: id.into(),
                    environment_id: id.into(),
                    display_name: display_name.into(),
                })
                .collect())
            }
        }
        let catalog = Catalog::new(DiscoveryMode::Native);
        catalog.attach_platform(Arc::new(Phone))?;
        let manager = EnvironmentManager::default_for_tests();
        let local_root = PathUri::parse("file:///local/project")?;
        let termux_root = PathUri::parse("file:///termux/project")?;
        let selection = |id: &str, cwd: PathUri| {
            TurnEnvironmentSelection::new(
                TurnEnvironmentRequest {
                    environment_id: id.into(),
                    workspace_roots: vec![cwd.clone()],
                    cwd,
                    config: EnvironmentConfigState::FromThread,
                },
                &[],
            )
        };
        let plan = prepare_binding(
            &catalog,
            &manager,
            vec![
                selection("local", local_root.clone()),
                selection("local:termux", termux_root.clone()),
            ],
            "local:termux".into(),
            PathUri::parse("file:///termux/default")?,
        )
        .await
        .map_err(anyhow::Error::msg)?;
        assert_eq!(plan.change, BindingChange::DefaultExecutor);
        assert_eq!(plan.primary.environment_id, "local:termux");
        assert_eq!(plan.primary.workspace_roots, [termux_root.clone()]);
        assert_eq!(plan.secondary[0].environment_id, "local");
        assert_eq!(plan.secondary[0].workspace_roots, [local_root.clone()]);

        let shell = crate::adapters::android_shell::ID;
        let android_root = PathUri::parse("file:///")?;
        let plan = prepare_binding(
            &catalog,
            &manager,
            vec![
                selection("local:termux", termux_root.clone()),
                selection("local", local_root),
            ],
            shell.into(),
            android_root.clone(),
        )
        .await
        .map_err(anyhow::Error::msg)?;
        assert_eq!(plan.change, BindingChange::DefaultExecutor);
        assert_eq!(plan.primary.environment_id, shell);
        assert_eq!(plan.primary.cwd, android_root);
        assert_eq!(plan.secondary[0].cwd, termux_root);
        Ok(())
    }
}

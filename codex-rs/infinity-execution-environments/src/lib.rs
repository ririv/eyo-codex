//! Shared execution environment discovery and SSH configuration.

pub mod actions;
pub mod ssh;
pub mod ssh_password;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use codex_exec_server::{EnvironmentManager, EnvironmentObservedStatus, LOCAL_ENVIRONMENT_ID};
use serde::Serialize;

/// The capabilities expected from the host platform.
pub enum DiscoveryMode {
    Unsupported,
    Native,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderCandidate {
    pub id: String,
    pub environment_id: String,
    pub display_name: String,
}

/// A platform read port. Discovery must not connect or ask for permissions.
pub trait PlatformDiscovery: Send + Sync {
    fn discover(&self) -> Result<Vec<ProviderCandidate>, String>;
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "availability", rename_all = "camelCase")]
pub enum PlatformProviders {
    Unsupported,
    Available { providers: Vec<ProviderCandidate> },
}

enum DiscoverySource {
    Unsupported,
    AwaitingNative,
    Native(Arc<dyn PlatformDiscovery>),
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("平台不支持执行环境发现")]
    Unsupported,
    #[error("平台执行环境发现尚未接入")]
    NotAttached,
    #[error("执行环境目录不可用")]
    Lock,
    #[error("平台执行环境发现失败：{0}")]
    Discovery(String),
    #[error(transparent)]
    Storage(#[from] ssh::Error),
    #[error("执行环境目录任务失败：{0}")]
    Task(#[from] tokio::task::JoinError),
}

pub struct Catalog {
    ssh: Arc<ssh::Store>,
    discovery: RwLock<DiscoverySource>,
}

impl Catalog {
    pub fn new(mode: DiscoveryMode) -> Self {
        Self {
            ssh: Arc::default(),
            discovery: RwLock::new(match mode {
                DiscoveryMode::Unsupported => DiscoverySource::Unsupported,
                DiscoveryMode::Native => DiscoverySource::AwaitingNative,
            }),
        }
    }

    pub fn ssh_store(&self) -> Arc<ssh::Store> {
        self.ssh.clone()
    }

    pub fn attach_platform(&self, callback: Arc<dyn PlatformDiscovery>) -> Result<(), Error> {
        let mut source = self.discovery.write().map_err(|_| Error::Lock)?;
        if matches!(*source, DiscoverySource::Unsupported) {
            return Err(Error::Unsupported);
        }
        *source = DiscoverySource::Native(callback);
        Ok(())
    }

    pub async fn platform_providers(&self) -> Result<PlatformProviders, Error> {
        let callback = match &*self.discovery.read().map_err(|_| Error::Lock)? {
            DiscoverySource::Unsupported => return Ok(PlatformProviders::Unsupported),
            DiscoverySource::AwaitingNative => return Err(Error::NotAttached),
            DiscoverySource::Native(callback) => callback.clone(),
        };
        // PackageManager 可能经过 Binder，不占用宿主的异步工作线程。
        let providers = tokio::task::spawn_blocking(move || callback.discover())
            .await?
            .map_err(Error::Discovery)?;
        let mut ids = HashSet::new();
        let mut environment_ids = HashSet::new();
        for provider in &providers {
            if provider.id.trim().is_empty()
                || provider.display_name.trim().is_empty()
                || provider.environment_id.trim().is_empty()
                || !provider
                    .environment_id
                    .strip_prefix("local:")
                    .is_some_and(|suffix| !suffix.is_empty())
                || !ids.insert(provider.id.as_str())
                || !environment_ids.insert(provider.environment_id.as_str())
            {
                return Err(Error::Discovery(
                    "平台返回了无效或重复的执行环境标识".to_owned(),
                ));
            }
        }
        Ok(PlatformProviders::Available { providers })
    }

    pub async fn list(
        &self,
        home: PathBuf,
        manager: &EnvironmentManager,
    ) -> Result<Inventory, Error> {
        let platform = self.platform_providers().await?;
        let store = self.ssh_store();
        let saved_profiles = tokio::task::spawn_blocking(move || store.summaries(&home)).await??;
        let mut bind_targets = Vec::new();
        if manager.try_local_environment().is_some() {
            bind_targets.push(BindTarget {
                environment_id: LOCAL_ENVIRONMENT_ID.to_owned(),
                display_name: "Local".to_owned(),
                kind: BindTargetKind::LocalDevice,
            });
        }
        let mut saved_ssh_profiles = Vec::with_capacity(saved_profiles.len());
        for profile in saved_profiles {
            let status = connection_status(manager, &profile.environment_id).await;
            if matches!(status, ConnectionStatus::Connected) {
                bind_targets.push(BindTarget {
                    environment_id: profile.environment_id.clone(),
                    display_name: profile.display_name.clone(),
                    kind: BindTargetKind::SshDevice,
                });
            }
            saved_ssh_profiles.push(SavedSshCandidate { profile, status });
        }
        let mut on_device_executors = Vec::new();
        if let PlatformProviders::Available { providers } = platform {
            for provider in providers {
                let status = connection_status(manager, &provider.environment_id).await;
                if matches!(status, ConnectionStatus::Connected) {
                    bind_targets.push(BindTarget {
                        environment_id: provider.environment_id.clone(),
                        display_name: provider.display_name.clone(),
                        kind: BindTargetKind::OnDeviceExecutor,
                    });
                }
                on_device_executors.push(PlatformCandidateStatus { provider, status });
            }
        }
        Ok(Inventory {
            bind_targets,
            saved_ssh_profiles,
            on_device_executors,
        })
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Inventory {
    bind_targets: Vec<BindTarget>,
    saved_ssh_profiles: Vec<SavedSshCandidate>,
    on_device_executors: Vec<PlatformCandidateStatus>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct BindTarget {
    environment_id: String,
    display_name: String,
    kind: BindTargetKind,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
enum BindTargetKind {
    LocalDevice,
    SshDevice,
    OnDeviceExecutor,
}

#[derive(Debug, Serialize)]
struct SavedSshCandidate {
    #[serde(flatten)]
    profile: ssh::ProfileSummary,
    status: ConnectionStatus,
}

#[derive(Debug, Serialize)]
struct PlatformCandidateStatus {
    #[serde(flatten)]
    provider: ProviderCandidate,
    status: ConnectionStatus,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
enum ConnectionStatus {
    Available,
    Pending,
    Connected,
    Disconnected,
}

async fn connection_status(manager: &EnvironmentManager, id: &str) -> ConnectionStatus {
    match manager.get_environment_status(id).await {
        None => ConnectionStatus::Available,
        Some(EnvironmentObservedStatus::Pending) => ConnectionStatus::Pending,
        Some(EnvironmentObservedStatus::Ready) => ConnectionStatus::Connected,
        Some(EnvironmentObservedStatus::Disconnected { .. }) => ConnectionStatus::Disconnected,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Discovery(AtomicBool);

    impl PlatformDiscovery for Discovery {
        fn discover(&self) -> Result<Vec<ProviderCandidate>, String> {
            Ok(if self.0.load(Ordering::Relaxed) {
                vec![ProviderCandidate {
                    id: "local:termux".to_owned(),
                    environment_id: "local:termux".to_owned(),
                    display_name: "Termux".to_owned(),
                }]
            } else {
                Vec::new()
            })
        }
    }

    #[tokio::test]
    async fn discovers_live_native_candidates_after_attachment() -> anyhow::Result<()> {
        let catalog = Catalog::new(DiscoveryMode::Native);
        assert!(matches!(
            catalog.platform_providers().await,
            Err(Error::NotAttached)
        ));
        let discovery = Arc::new(Discovery(AtomicBool::new(false)));
        catalog.attach_platform(discovery.clone())?;
        assert_eq!(
            catalog.platform_providers().await?,
            PlatformProviders::Available { providers: vec![] }
        );
        discovery.0.store(true, Ordering::Relaxed);
        let result = serde_json::to_value(catalog.platform_providers().await?)?;
        assert_eq!(result["providers"][0]["environmentId"], "local:termux");
        assert_eq!(result["availability"], "available");
        Ok(())
    }

    #[tokio::test]
    async fn platform_without_discovery_is_distinct_from_an_empty_list() -> anyhow::Result<()> {
        let catalog = Catalog::new(DiscoveryMode::Unsupported);
        assert_eq!(
            catalog.platform_providers().await?,
            PlatformProviders::Unsupported
        );
        Ok(())
    }

    #[tokio::test]
    async fn inventory_lists_on_device_executors_separately_from_bind_targets() -> anyhow::Result<()>
    {
        let catalog = Catalog::new(DiscoveryMode::Native);
        catalog.attach_platform(Arc::new(Discovery(AtomicBool::new(true))))?;
        let home = tempfile::tempdir()?;
        let manager = EnvironmentManager::default_for_tests();
        let inventory = serde_json::to_value(catalog.list(home.path().into(), &manager).await?)?;
        assert_eq!(
            inventory["bindTargets"],
            serde_json::json!([{"environmentId": "local", "displayName": "Local", "kind": "localDevice"}])
        );
        assert_eq!(
            inventory["onDeviceExecutors"][0]["environmentId"],
            "local:termux"
        );
        assert_eq!(inventory["onDeviceExecutors"][0]["status"], "available");
        assert!(inventory.get("available").is_none());
        Ok(())
    }
}

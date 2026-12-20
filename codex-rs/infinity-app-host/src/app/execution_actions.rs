//! Adapts the execution environment service to the host runtime and confirmation transport.

use std::{
    num::NonZeroU16,
    sync::{Arc, Weak},
};

use codex_core::{CodexThread, ThreadManager};
use codex_exec_server::{Environment, EnvironmentObservedStatus, LOCAL_ENVIRONMENT_ID};
use codex_utils_path_uri::PathUri;
use infinity_execution_environments::{
    actions::{
        Credentials, Decision, Host, OpenedEnvironment, Operation, PrivateKeyAvailability, Prompt,
        Provider, Scope, VerifiedHostKey,
    },
    ssh,
};

use crate::{
    adapters::{
        ssh_execution_provider::{
            SshAuthentication, SshExecutionMode, SshExecutionProviderConfiguration,
            SshHostKeyVerification, inspect_ssh_host_key,
        },
        uniffi::{CodexEngine, ExecutionProviderTransport},
    },
    transport::jsonrpc_v2::{JsonRpcState, execution_approval, handlers::ext::turn_environment},
};

pub(crate) struct ExecutionHost {
    state: Weak<JsonRpcState>,
}

impl ExecutionHost {
    pub(crate) fn new(state: &Arc<JsonRpcState>) -> Self {
        Self {
            state: Arc::downgrade(state),
        }
    }

    fn state(&self) -> Result<Arc<JsonRpcState>, String> {
        self.state
            .upgrade()
            .ok_or_else(|| "执行环境宿主已关闭".to_owned())
    }

    fn manager(&self) -> Result<Arc<ThreadManager>, String> {
        self.state()?
            .execution_thread_manager
            .get()
            .and_then(Weak::upgrade)
            .ok_or_else(|| "执行环境宿主尚未就绪".to_owned())
    }

    async fn thread(&self, scope: &Scope) -> Result<Arc<CodexThread>, String> {
        let thread = self
            .manager()?
            .get_thread(scope.thread_id)
            .await
            .map_err(error_text)?;
        thread
            .current_turn_environment_selections(&scope.turn_id)
            .await
            .ok_or_else(|| "发起工具调用的轮次已结束".to_owned())?;
        Ok(thread)
    }

    fn environment(&self, id: &str) -> Result<Arc<Environment>, String> {
        self.manager()?
            .environment_manager()
            .get_environment(id)
            .ok_or_else(|| environment_not_ready(id))
    }

    async fn opened(environment: &Environment) -> Result<OpenedEnvironment, String> {
        let info = environment.force_info().await.map_err(error_text)?;
        let cwd = info.cwd.ok_or_else(|| "执行环境没有工作目录".to_owned())?;
        Ok(OpenedEnvironment {
            cwd,
            shell_name: info.shell.name,
            shell_path: info.shell.path,
            platform_os: info.platform_os,
            executor_version: info.executor_version,
        })
    }
}

impl Host for ExecutionHost {
    fn require_live<'a>(&'a self, scope: &'a Scope) -> Operation<'a, ()> {
        Box::pin(async move { self.thread(scope).await.map(|_| ()) })
    }

    fn private_key_availability(&self, path: String) -> Operation<'_, PrivateKeyAvailability> {
        Box::pin(async move {
            tokio::task::spawn_blocking(move || match russh::keys::load_secret_key(path, None) {
                Ok(_) => Ok(PrivateKeyAvailability::Ready),
                Err(russh::keys::Error::KeyIsEncrypted) => {
                    Ok(PrivateKeyAvailability::PassphraseRequired)
                }
                Err(error) => Err(format!("无法读取 SSH 私钥：{error}")),
            })
            .await
            .map_err(error_text)?
        })
    }

    fn confirm<'a>(&'a self, scope: &'a Scope, prompt: Prompt) -> Operation<'a, Decision> {
        Box::pin(async move {
            execution_approval::confirm(
                &self.state()?,
                scope.thread_id,
                scope.turn_id.clone(),
                prompt,
            )
            .await
        })
    }

    fn inspect(
        &self,
        host: String,
        port: NonZeroU16,
        timeout_ms: u32,
    ) -> Operation<'_, ssh::HostIdentity> {
        Box::pin(async move {
            let info = inspect_ssh_host_key(host.clone(), port.get(), timeout_ms.into())
                .await
                .map_err(error_text)?;
            Ok(ssh::HostIdentity {
                host,
                port,
                algorithm: info.algorithm,
                sha256_fingerprint: info.sha256_fingerprint,
            })
        })
    }

    fn open_ssh(
        &self,
        environment_id: String,
        profile: ssh::ProfileInput,
        verification: VerifiedHostKey,
        credentials: Credentials,
        before_register: Operation<'static, ()>,
    ) -> Operation<'_, OpenedEnvironment> {
        Box::pin(async move {
            let authentication = match credentials {
                Credentials::Password { password } => SshAuthentication::Password { password },
                Credentials::PrivateKeyFile { path, passphrase } => {
                    SshAuthentication::PrivateKeyFile { path, passphrase }
                }
            };
            let host_key_verification = match verification {
                VerifiedHostKey::Sha256Fingerprint { fingerprint } => {
                    SshHostKeyVerification::Sha256Fingerprint { fingerprint }
                }
                VerifiedHostKey::KnownHostsFile { path } => {
                    SshHostKeyVerification::KnownHostsFile { path }
                }
            };
            let mode = match profile.mode {
                ssh::Mode::Direct {} => SshExecutionMode::Direct,
                ssh::Mode::CodexExecServer { remote_command } => {
                    SshExecutionMode::CodexExecServer { remote_command }
                }
            };
            let reuse_password_for = match profile.mac_screen_sharing_auth {
                ssh::MacScreenSharingAuth::ReuseSshPassword => {
                    profile.remote_desktop_port.map(|port| port.get())
                }
                ssh::MacScreenSharingAuth::Prompt => None,
            };
            CodexEngine::register_execution_provider_after(
                environment_id.clone(),
                ExecutionProviderTransport::Ssh {
                    configuration: SshExecutionProviderConfiguration {
                        host: profile.host,
                        port: profile.port.get(),
                        username: profile.username,
                        authentication,
                        host_key_verification,
                        mode,
                        connect_timeout_ms: profile.connect_timeout_ms.get().into(),
                        keepalive_interval_ms: profile.keepalive_interval_ms.get().into(),
                        keepalive_max: profile
                            .keepalive_max
                            .get()
                            .try_into()
                            .map_err(|_| "SSH 保活次数超出范围")?,
                    },
                },
                reuse_password_for,
                async {
                    before_register
                        .await
                        .map_err(crate::transport::error::RpcBridgeError::Internal)
                },
            )
            .await
            .map_err(error_text)?;
            let environment = self.environment(&environment_id)?;
            Self::opened(&environment).await
        })
    }

    fn open_registered(&self, id: String) -> Operation<'_, OpenedEnvironment> {
        Box::pin(async move {
            let environment = self.environment(&id)?;
            if environment.status().await != EnvironmentObservedStatus::Ready {
                return Err(environment_not_ready(&id));
            }
            Self::opened(&environment).await
        })
    }

    fn bind<'a>(
        &'a self,
        scope: &'a Scope,
        id: String,
        cwd: PathUri,
        provider: Option<Provider>,
    ) -> Operation<'a, PathUri> {
        Box::pin(async move {
            let state = self.state()?;
            let thread = self.thread(scope).await?;
            let current = thread
                .current_turn_environment_selections(&scope.turn_id)
                .await
                .ok_or_else(|| "发起工具调用的轮次已结束".to_owned())?;
            let plan = turn_environment::prepare_binding(
                &state.execution_catalog,
                &self.manager()?.environment_manager(),
                current,
                id,
                cwd,
            )
            .await?;
            let changed_device = plan.change == turn_environment::BindingChange::Device;
            if changed_device {
                let store = state.project_store.get().ok_or("项目存储未就绪")?;
                let db = thread.state_db();
                if crate::transport::jsonrpc_v2::project_workspaces::thread_project(
                    store.as_ref(),
                    db.as_ref(),
                    scope.thread_id,
                )
                .await
                .map_err(error_text)?
                .is_some()
                {
                    return Err("项目会话使用项目指定的执行环境，请在独立会话中切换".into());
                }
            }
            let actual_cwd = plan.cwd().clone();
            turn_environment::apply_binding(&thread, scope.turn_id.clone(), plan).await?;
            // 本机更换默认执行器只影响这一轮，不能覆盖用户保存的设备和项目目录。
            if changed_device {
                execution_approval::publish_binding(
                    &state,
                    scope.thread_id,
                    actual_cwd.clone(),
                    provider,
                );
            }
            Ok(actual_cwd)
        })
    }

    fn connection_changed(&self, scope: &Scope, provider: Provider) {
        if let Some(state) = self.state.upgrade() {
            execution_approval::provider_connected(&state, scope.thread_id, provider);
        }
    }
}

fn error_text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn environment_not_ready(id: &str) -> String {
    if id == LOCAL_ENVIRONMENT_ID {
        "本机执行环境不可用".to_owned()
    } else {
        format!("执行环境尚未连接：{id}")
    }
}

//! Composes execution environment actions with host transport and user confirmation ports.

use std::{
    future::Future,
    num::{NonZeroU16, NonZeroU32},
    path::PathBuf,
    pin::Pin,
    sync::Arc,
};

use codex_exec_server::LOCAL_ENVIRONMENT_ID;
use codex_protocol::ThreadId;
use codex_utils_path_uri::PathUri;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::ssh_password::PasswordStatus;
use crate::{Catalog, PlatformProviders, ProviderCandidate, ssh};

const CONNECT_TIMEOUT_MS: u32 = 10_000;
const KEEPALIVE_INTERVAL_MS: u32 = 30_000;
const KEEPALIVE_MAX: u32 = 3;
const DEFAULT_REMOTE_COMMAND: &str =
    "PATH=/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin codex exec-server --listen stdio";

pub type Operation<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

pub struct Scope {
    pub thread_id: ThreadId,
    pub turn_id: String,
}

pub enum Action {
    Bind {
        environment_id: String,
    },
    Inspect {
        host: String,
        port: u16,
    },
    Connect {
        target: Target,
        bind_current_thread: bool,
    },
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Target {
    Saved {
        profile_id: String,
    },
    New {
        display_name: Option<String>,
        host: String,
        #[serde(default = "default_port")]
        port: u16,
        username: Option<String>,
        authentication: ssh::Authentication,
        #[serde(default)]
        mode: NewMode,
    },
}

#[derive(Default, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum NewMode {
    #[default]
    Direct,
    CodexExecServer {
        remote_command: Option<String>,
    },
}

pub fn default_port() -> u16 {
    22
}

#[derive(Clone, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum HostVerification {
    Ready {
        verification: VerifiedHostKey,
    },
    ConfirmFirstUse {
        observed: ssh::HostIdentity,
    },
    HostKeyChanged {
        observed: ssh::HostIdentity,
        trusted: ssh::HostIdentity,
    },
}

#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum VerifiedHostKey {
    Sha256Fingerprint { fingerprint: String },
    KnownHostsFile { path: String },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum ApprovedHost {
    Ready { verification: VerifiedHostKey },
    ConfirmFirstUse { observed: ssh::HostIdentity },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConnectSavedSshParams {
    pub profile_id: Uuid,
    pub profile: ssh::ProfileInput,
    pub verification: ApprovedHost,
    pub authentication: AuthenticationInput,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConnectConfiguredSshParams {
    pub profile_id: Uuid,
}

#[derive(Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ConfiguredSshConnection {
    Connected {
        provider: Provider,
    },
    InputRequired {
        profile: ssh::ProfileInput,
        verification: HostVerification,
        password_status: PasswordStatus,
    },
}

#[derive(Clone, Copy)]
pub enum PrivateKeyAvailability {
    Ready,
    PassphraseRequired,
}

enum ConfiguredConnectionPlan {
    Ready {
        verification: VerifiedHostKey,
        authentication: AuthenticationInput,
    },
    InputRequired {
        verification: HostVerification,
        password_status: PasswordStatus,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VerifyHostParams {
    pub host: String,
    pub port: NonZeroU16,
    pub host_key_verification: ssh::Verification,
    pub connect_timeout_ms: NonZeroU32,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileDraft {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    display_name: Option<String>,
    host: String,
    port: NonZeroU16,
    username: Option<String>,
    authentication: ssh::Authentication,
    host_key_verification: ssh::Verification,
    mode: ssh::Mode,
    #[serde(skip_serializing_if = "Option::is_none")]
    remote_desktop_port: Option<NonZeroU16>,
    mac_screen_sharing_auth: ssh::MacScreenSharingAuth,
    connect_timeout_ms: NonZeroU32,
    keepalive_interval_ms: NonZeroU32,
    keepalive_max: NonZeroU32,
}

#[derive(Clone, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Prompt {
    Connect {
        profile: Box<ProfileDraft>,
        verification: HostVerification,
        bind_current_thread: bool,
        password_status: PasswordStatus,
    },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum Decision {
    Decline,
    Connect {
        username: String,
        authentication: AuthenticationInput,
    },
}

// 网页只能提交新密码或引用已保存的密码，不能读取明文。
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum AuthenticationInput {
    Password {
        password: String,
        #[serde(default)]
        remember: bool,
    },
    SavedPassword,
    PrivateKeyFile {
        path: String,
        passphrase: Option<String>,
    },
}

impl AuthenticationInput {
    fn validate(&self, expected: &ssh::Authentication) -> Result<(), String> {
        match (expected, self) {
            (ssh::Authentication::Password {}, Self::Password { password, .. })
                if !password.is_empty() =>
            {
                Ok(())
            }
            (ssh::Authentication::Password {}, Self::SavedPassword) => Ok(()),
            (
                ssh::Authentication::PrivateKeyFile { path },
                Self::PrivateKeyFile { path: supplied, .. },
            ) if !path.is_empty() && path == supplied => Ok(()),
            _ => Err("SSH 凭据与确认中的认证方式不匹配".into()),
        }
    }
}

// 不实现 Debug 或 Serialize，凭据只在宿主确认答复到 SSH 认证之间流转。
pub enum Credentials {
    Password {
        password: String,
    },
    PrivateKeyFile {
        path: String,
        passphrase: Option<String>,
    },
}

#[derive(Clone, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Reconnect {
    Manual,
    PlatformProvider { provider_id: String },
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Provider {
    #[serde(flatten)]
    pub candidate: ProviderCandidate,
    pub shell_name: String,
    pub shell_path: String,
    pub cwd: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform_os: Option<String>,
    pub executor_version: String,
    pub reconnect: Reconnect,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_desktop_port: Option<NonZeroU16>,
}

pub struct OpenedEnvironment {
    pub cwd: PathUri,
    pub shell_name: String,
    pub shell_path: String,
    pub platform_os: Option<String>,
    pub executor_version: String,
}

pub trait Host: Send + Sync {
    fn require_live<'a>(&'a self, scope: &'a Scope) -> Operation<'a, ()>;
    fn confirm<'a>(&'a self, scope: &'a Scope, request: Prompt) -> Operation<'a, Decision>;
    fn private_key_availability(&self, path: String) -> Operation<'_, PrivateKeyAvailability>;
    fn inspect(
        &self,
        host: String,
        port: NonZeroU16,
        timeout_ms: u32,
    ) -> Operation<'_, ssh::HostIdentity>;
    fn open_ssh(
        &self,
        environment_id: String,
        profile: ssh::ProfileInput,
        verification: VerifiedHostKey,
        credentials: Credentials,
        before_register: Operation<'static, ()>,
    ) -> Operation<'_, OpenedEnvironment>;
    fn open_registered(&self, environment_id: String) -> Operation<'_, OpenedEnvironment>;
    fn bind<'a>(
        &'a self,
        scope: &'a Scope,
        environment_id: String,
        cwd: PathUri,
        provider: Option<Provider>,
    ) -> Operation<'a, PathUri>;
    fn connection_changed(&self, scope: &Scope, provider: Provider);
}

pub struct Service {
    home: PathBuf,
    catalog: Arc<Catalog>,
    host: Arc<dyn Host>,
}

impl Service {
    pub fn new(home: PathBuf, catalog: Arc<Catalog>, host: Arc<dyn Host>) -> Self {
        Self {
            home,
            catalog,
            host,
        }
    }

    pub async fn execute(&self, scope: Scope, action: Action) -> Result<Value, String> {
        self.host.require_live(&scope).await?;
        match action {
            Action::Bind { environment_id } => {
                self.bind(&scope, required(environment_id, "环境 ID")?)
                    .await
            }
            Action::Inspect { host, port } => {
                let observed = self
                    .host
                    .inspect(
                        required(host, "主机地址")?,
                        checked_port(port)?,
                        CONNECT_TIMEOUT_MS,
                    )
                    .await?;
                Ok(
                    json!({"algorithm":observed.algorithm, "sha256Fingerprint":observed.sha256_fingerprint}),
                )
            }
            Action::Connect {
                target,
                bind_current_thread,
            } => self.connect(&scope, target, bind_current_thread).await,
        }
    }

    async fn bind(&self, scope: &Scope, id: String) -> Result<Value, String> {
        if id == LOCAL_ENVIRONMENT_ID {
            let opened = self.host.open_registered(id.clone()).await?;
            let cwd = self
                .host
                .bind(scope, id.clone(), opened.cwd, None)
                .await?
                .inferred_native_path_string();
            return Ok(
                json!({"type":"bound", "environmentId":id, "displayName":"本机", "cwd":cwd, "effectiveOn":"nextStep"}),
            );
        }

        let (candidate, reconnect) = if let Some(profile_id) = id.strip_prefix("ssh:") {
            let profile = self.saved(profile_id).await?;
            (
                ProviderCandidate {
                    id: id.clone(),
                    environment_id: id.clone(),
                    display_name: label(&profile),
                },
                Reconnect::Manual,
            )
        } else {
            let PlatformProviders::Available { providers } = self
                .catalog
                .platform_providers()
                .await
                .map_err(error_text)?
            else {
                return Err("当前平台没有可绑定的本机执行器".into());
            };
            let candidate = providers
                .into_iter()
                .find(|item| item.environment_id == id)
                .ok_or_else(|| format!("不存在这个环境或本机执行器：{id}"))?;
            let reconnect = Reconnect::PlatformProvider {
                provider_id: candidate.id.clone(),
            };
            (candidate, reconnect)
        };
        let opened = self.host.open_registered(id.clone()).await?;
        let (cwd, provider) = provider_details(candidate, reconnect, opened);
        let display_name = provider.candidate.display_name.clone();
        let cwd = self
            .host
            .bind(scope, id.clone(), cwd, Some(provider))
            .await?
            .inferred_native_path_string();
        Ok(
            json!({"type":"bound", "environmentId":id, "displayName":display_name, "cwd":cwd, "effectiveOn":"nextStep"}),
        )
    }

    async fn connect(&self, scope: &Scope, target: Target, bind: bool) -> Result<Value, String> {
        let (saved_id, draft, plan, password_status) = match target {
            Target::Saved { profile_id } => {
                let id = parse_id(&profile_id)?;
                let profile = self.saved(&profile_id).await?;
                match self.configured_plan(id, &profile).await? {
                    ConfiguredConnectionPlan::Ready {
                        verification,
                        authentication,
                    } => {
                        self.host.require_live(scope).await?;
                        let (cwd, provider) = self
                            .open_connection(
                                &profile_id,
                                profile,
                                ApprovedHost::Ready { verification },
                                authentication,
                            )
                            .await?;
                        return self
                            .finish_connection(scope, &profile_id, cwd, provider, bind)
                            .await;
                    }
                    ConfiguredConnectionPlan::InputRequired {
                        verification,
                        password_status,
                    } => (
                        Some(id),
                        ProfileDraft::saved(id, profile),
                        verification,
                        password_status,
                    ),
                }
            }
            Target::New {
                display_name,
                host,
                port,
                username,
                authentication,
                mode,
            } => {
                let draft = ProfileDraft {
                    id: format!("pending:{}", Uuid::new_v4()),
                    display_name: display_name
                        .map(|value| required(value, "显示名称"))
                        .transpose()?,
                    host: required(host, "主机地址")?,
                    port: checked_port(port)?,
                    username: username
                        .map(|value| required(value, "用户名"))
                        .transpose()?,
                    authentication: match authentication {
                        ssh::Authentication::PrivateKeyFile { path } => {
                            ssh::Authentication::PrivateKeyFile {
                                path: required(path, "SSH 私钥路径")?,
                            }
                        }
                        ssh::Authentication::Password {} => ssh::Authentication::Password {},
                    },
                    host_key_verification: ssh::Verification::FirstUse {},
                    mode: match mode {
                        NewMode::Direct => ssh::Mode::Direct {},
                        NewMode::CodexExecServer { remote_command } => ssh::Mode::CodexExecServer {
                            remote_command: remote_command
                                .map(|value| required(value, "远端命令"))
                                .transpose()?
                                .unwrap_or_else(|| DEFAULT_REMOTE_COMMAND.to_owned()),
                        },
                    },
                    remote_desktop_port: None,
                    mac_screen_sharing_auth: ssh::MacScreenSharingAuth::default(),
                    connect_timeout_ms: NonZeroU32::new(CONNECT_TIMEOUT_MS)
                        .expect("固定连接时限非零"),
                    keepalive_interval_ms: NonZeroU32::new(KEEPALIVE_INTERVAL_MS)
                        .expect("固定保活间隔非零"),
                    keepalive_max: NonZeroU32::new(KEEPALIVE_MAX).expect("固定保活次数非零"),
                };
                let verification = self
                    .verify_host(VerifyHostParams {
                        host: draft.host.clone(),
                        port: draft.port,
                        host_key_verification: draft.host_key_verification.clone(),
                        connect_timeout_ms: draft.connect_timeout_ms,
                    })
                    .await?;
                let status = self
                    .connection_password_status(None, &draft.authentication)
                    .await?;
                (None, draft, verification, status)
            }
        };
        let decision = self
            .host
            .confirm(
                scope,
                Prompt::Connect {
                    profile: Box::new(draft.clone()),
                    verification: plan.clone(),
                    bind_current_thread: bind,
                    password_status,
                },
            )
            .await?;
        let Decision::Connect {
            username,
            authentication,
        } = decision
        else {
            return Err("用户取消了 SSH 连接".to_owned());
        };
        let approval = match plan {
            HostVerification::Ready { verification } => ApprovedHost::Ready { verification },
            HostVerification::ConfirmFirstUse { observed } => {
                ApprovedHost::ConfirmFirstUse { observed }
            }
            HostVerification::HostKeyChanged { .. } => {
                return Err("SSH 主机指纹已变化；须先忘记旧指纹并重新确认".into());
            }
        };
        let profile = draft.confirmed(required(username, "用户名")?);
        // 先校验答复，再允许更新或创建配置；无效答复不能清除旧密码。
        authentication.validate(&profile.authentication)?;
        self.host.require_live(scope).await?;
        if matches!(authentication, AuthenticationInput::SavedPassword) {
            let id = saved_id.ok_or("新 SSH 连接没有已保存的密码")?;
            if !self
                .saved(&id.to_string())
                .await?
                .same_password_target(&profile)
            {
                return Err("SSH 认证目标已变化，请重新输入密码".into());
            }
        }
        let record = self
            .store(match saved_id {
                Some(id) => ssh::Request::UpdateProfile {
                    id,
                    profile: profile.clone(),
                },
                None => ssh::Request::CreateProfile {
                    profile: profile.clone(),
                },
            })
            .await?;
        let profile_id = record["id"].as_str().ok_or("SSH 仓库缺少配置 ID")?;
        let (cwd, provider) = self
            .open_connection(profile_id, profile, approval, authentication)
            .await?;
        self.finish_connection(scope, profile_id, cwd, provider, bind)
            .await
    }

    async fn finish_connection(
        &self,
        scope: &Scope,
        profile_id: &str,
        cwd: PathUri,
        provider: Provider,
        bind: bool,
    ) -> Result<Value, String> {
        let id = &provider.candidate.environment_id;
        let result = json!({"type":"connected", "profileId":profile_id, "environmentId":id,
            "displayName":provider.candidate.display_name, "cwd":provider.cwd, "boundToCurrentThread":bind,
            "effectiveOn":bind.then_some("nextStep")});
        if bind {
            self.host
                .bind(scope, id.clone(), cwd, Some(provider.clone()))
                .await?;
        }
        if !bind || provider.remote_desktop_port.is_some() {
            self.host.connection_changed(scope, provider);
        }
        Ok(result)
    }

    pub async fn connect_configured_ssh(
        &self,
        request: ConnectConfiguredSshParams,
    ) -> Result<ConfiguredSshConnection, String> {
        let id = request.profile_id.to_string();
        let profile = self.saved(&id).await?;
        match self.configured_plan(request.profile_id, &profile).await? {
            ConfiguredConnectionPlan::Ready {
                verification,
                authentication,
            } => {
                let (_, provider) = self
                    .open_connection(
                        &id,
                        profile,
                        ApprovedHost::Ready { verification },
                        authentication,
                    )
                    .await?;
                Ok(ConfiguredSshConnection::Connected { provider })
            }
            ConfiguredConnectionPlan::InputRequired {
                verification,
                password_status,
            } => Ok(ConfiguredSshConnection::InputRequired {
                profile,
                verification,
                password_status,
            }),
        }
    }

    async fn configured_plan(
        &self,
        id: Uuid,
        profile: &ssh::ProfileInput,
    ) -> Result<ConfiguredConnectionPlan, String> {
        let verification = self
            .verify_host(VerifyHostParams {
                host: profile.host.clone(),
                port: profile.port,
                host_key_verification: profile.host_key_verification.clone(),
                connect_timeout_ms: profile.connect_timeout_ms,
            })
            .await?;
        let password_status = self
            .connection_password_status(Some(id), &profile.authentication)
            .await?;
        if let HostVerification::Ready {
            verification: verified,
        } = &verification
        {
            let authentication = match (&profile.authentication, &password_status) {
                (ssh::Authentication::Password {}, PasswordStatus::Saved) => {
                    Some(AuthenticationInput::SavedPassword)
                }
                (ssh::Authentication::Password {}, _) => None,
                (ssh::Authentication::PrivateKeyFile { path }, _) => {
                    match self.host.private_key_availability(path.clone()).await? {
                        PrivateKeyAvailability::Ready => {
                            Some(AuthenticationInput::PrivateKeyFile {
                                path: path.clone(),
                                passphrase: None,
                            })
                        }
                        PrivateKeyAvailability::PassphraseRequired => None,
                    }
                }
            };
            if let Some(authentication) = authentication {
                return Ok(ConfiguredConnectionPlan::Ready {
                    verification: verified.clone(),
                    authentication,
                });
            }
        }
        Ok(ConfiguredConnectionPlan::InputRequired {
            verification,
            password_status,
        })
    }

    async fn connection_password_status(
        &self,
        id: Option<Uuid>,
        authentication: &ssh::Authentication,
    ) -> Result<PasswordStatus, String> {
        if matches!(authentication, ssh::Authentication::PrivateKeyFile { .. }) {
            return Ok(PasswordStatus::Unsupported);
        }
        let store = self.catalog.ssh_store();
        tokio::task::spawn_blocking(move || store.password_status(id))
            .await
            .map_err(error_text)
    }

    pub async fn connect_saved_ssh(
        &self,
        request: ConnectSavedSshParams,
    ) -> Result<Provider, String> {
        let profile_id = request.profile_id.to_string();
        let saved = self.saved(&profile_id).await?;
        // 不把在旧表单中确认的凭据用于后来被编辑或替换的目标。
        if saved != request.profile {
            return Err("SSH 配置已变化，请重新打开连接确认".into());
        }
        let (_, provider) = self
            .open_connection(
                &profile_id,
                saved,
                request.verification,
                request.authentication,
            )
            .await?;
        Ok(provider)
    }

    async fn open_connection(
        &self,
        profile_id: &str,
        profile: ssh::ProfileInput,
        approval: ApprovedHost,
        authentication: AuthenticationInput,
    ) -> Result<(PathUri, Provider), String> {
        authentication.validate(&profile.authentication)?;
        let (verification, remember) = self.approved_verification(&profile, approval).await?;
        let id = parse_id(profile_id)?;
        let store = self.catalog.ssh_store();
        let (authentication, password_to_save) = match authentication {
            AuthenticationInput::Password { password, remember } => {
                let password_to_save = if remember {
                    let (store, home, expected) =
                        (store.clone(), self.home.clone(), profile.clone());
                    let token = tokio::task::spawn_blocking(move || {
                        store.begin_password_save(&home, id, &expected)
                    })
                    .await
                    .map_err(error_text)?
                    .map_err(error_text)?;
                    Some((password.clone(), token))
                } else {
                    None
                };
                (Credentials::Password { password }, password_to_save)
            }
            AuthenticationInput::SavedPassword => {
                let (store, home, expected) = (store.clone(), self.home.clone(), profile.clone());
                let password =
                    tokio::task::spawn_blocking(move || store.read_password(&home, id, &expected))
                        .await
                        .map_err(error_text)?
                        .map_err(error_text)?;
                (Credentials::Password { password }, None)
            }
            AuthenticationInput::PrivateKeyFile { path, passphrase } => {
                (Credentials::PrivateKeyFile { path, passphrase }, None)
            }
        };
        check_credentials(&profile.authentication, &authentication)?;
        let candidate = ProviderCandidate {
            id: format!("ssh:{profile_id}"),
            environment_id: format!("ssh:{profile_id}"),
            display_name: label(&profile),
        };
        let home = self.home.clone();
        let expected = profile.clone();
        // SSH 认证和远端传输准备成功后才更新信任与凭据，再发布执行环境。
        let before_register: Operation<'static, ()> = Box::pin(async move {
            if remember.is_none() && password_to_save.is_none() {
                return Ok(());
            }
            tokio::task::spawn_blocking(move || {
                if let Some(identity) = remember {
                    store.remember_host_trust(&home, identity)?;
                }
                if let Some((password, token)) = password_to_save {
                    store.remember_password(&home, id, &expected, password, token)?;
                }
                Ok::<(), ssh::Error>(())
            })
            .await
            .map_err(error_text)?
            .map_err(error_text)
        });
        let remote_desktop_port = profile.remote_desktop_port;
        let opened = self
            .host
            .open_ssh(
                candidate.environment_id.clone(),
                profile,
                verification,
                authentication,
                before_register,
            )
            .await?;
        let (cwd, mut provider) = provider_details(candidate, Reconnect::Manual, opened);
        provider.remote_desktop_port = remote_desktop_port;
        Ok((cwd, provider))
    }

    async fn approved_verification(
        &self,
        profile: &ssh::ProfileInput,
        approval: ApprovedHost,
    ) -> Result<(VerifiedHostKey, Option<ssh::HostIdentity>), String> {
        let expected = match &profile.host_key_verification {
            ssh::Verification::Sha256Fingerprint { fingerprint } => {
                Some(VerifiedHostKey::Sha256Fingerprint {
                    fingerprint: fingerprint.clone(),
                })
            }
            ssh::Verification::KnownHostsFile { path } => {
                Some(VerifiedHostKey::KnownHostsFile { path: path.clone() })
            }
            ssh::Verification::FirstUse {} => None,
        };
        if let Some(expected) = expected {
            return match approval {
                ApprovedHost::Ready { verification } if verification == expected => {
                    Ok((expected, None))
                }
                _ => Err("SSH 主机验证方式已变化，请重新确认".into()),
            };
        }
        let trusted = self
            .read_host_trust(profile.host.clone(), profile.port)
            .await?;
        match approval {
            ApprovedHost::Ready { verification }
                if trusted
                    .as_ref()
                    .is_some_and(|host| pin(host) == verification) =>
            {
                Ok((verification, None))
            }
            ApprovedHost::ConfirmFirstUse { observed }
                if observed.host == profile.host
                    && observed.port == profile.port
                    && trusted
                        .as_ref()
                        .is_none_or(|host| host.has_same_key(&observed)) =>
            {
                Ok((pin(&observed), Some(observed)))
            }
            _ => Err("SSH 主机信任记录已变化，请重新确认".into()),
        }
    }

    pub async fn verify_host(&self, request: VerifyHostParams) -> Result<HostVerification, String> {
        let host = required(request.host, "主机地址")?;
        match request.host_key_verification {
            ssh::Verification::Sha256Fingerprint { fingerprint } => {
                return Ok(HostVerification::Ready {
                    verification: VerifiedHostKey::Sha256Fingerprint { fingerprint },
                });
            }
            ssh::Verification::KnownHostsFile { path } => {
                return Ok(HostVerification::Ready {
                    verification: VerifiedHostKey::KnownHostsFile { path },
                });
            }
            ssh::Verification::FirstUse {} => {}
        }
        let observed = self
            .host
            .inspect(host.clone(), request.port, request.connect_timeout_ms.get())
            .await?;
        let trusted = self.read_host_trust(host, request.port).await?;
        let Some(trusted) = trusted else {
            return Ok(HostVerification::ConfirmFirstUse { observed });
        };
        Ok(if trusted.has_same_key(&observed) {
            HostVerification::Ready {
                verification: pin(&trusted),
            }
        } else {
            HostVerification::HostKeyChanged { observed, trusted }
        })
    }

    async fn read_host_trust(
        &self,
        host: String,
        port: NonZeroU16,
    ) -> Result<Option<ssh::HostIdentity>, String> {
        let (store, home) = (self.catalog.ssh_store(), self.home.clone());
        tokio::task::spawn_blocking(move || store.read_host_trust(&home, &host, port))
            .await
            .map_err(error_text)?
            .map_err(error_text)
    }

    async fn saved(&self, id: &str) -> Result<ssh::ProfileInput, String> {
        let id = parse_id(id)?;
        let (store, home) = (self.catalog.ssh_store(), self.home.clone());
        tokio::task::spawn_blocking(move || store.profile(&home, id))
            .await
            .map_err(error_text)?
            .map_err(error_text)
    }

    async fn store(&self, request: ssh::Request) -> Result<Value, String> {
        let (store, home) = (self.catalog.ssh_store(), self.home.clone());
        tokio::task::spawn_blocking(move || store.request(&home, request))
            .await
            .map_err(error_text)?
            .map_err(error_text)
    }
}

impl ProfileDraft {
    fn saved(id: Uuid, profile: ssh::ProfileInput) -> Self {
        Self {
            id: id.to_string(),
            display_name: profile.display_name,
            host: profile.host,
            port: profile.port,
            username: Some(profile.username),
            authentication: profile.authentication,
            host_key_verification: profile.host_key_verification,
            mode: profile.mode,
            remote_desktop_port: profile.remote_desktop_port,
            mac_screen_sharing_auth: profile.mac_screen_sharing_auth,
            connect_timeout_ms: profile.connect_timeout_ms,
            keepalive_interval_ms: profile.keepalive_interval_ms,
            keepalive_max: profile.keepalive_max,
        }
    }

    fn confirmed(self, username: String) -> ssh::ProfileInput {
        ssh::ProfileInput {
            display_name: self.display_name,
            host: self.host,
            port: self.port,
            username,
            authentication: self.authentication,
            host_key_verification: self.host_key_verification,
            mode: self.mode,
            remote_desktop_port: self.remote_desktop_port,
            mac_screen_sharing_auth: self.mac_screen_sharing_auth,
            connect_timeout_ms: self.connect_timeout_ms,
            keepalive_interval_ms: self.keepalive_interval_ms,
            keepalive_max: self.keepalive_max,
        }
    }
}

fn provider_details(
    candidate: ProviderCandidate,
    reconnect: Reconnect,
    opened: OpenedEnvironment,
) -> (PathUri, Provider) {
    let provider = Provider {
        candidate,
        shell_name: opened.shell_name,
        shell_path: opened.shell_path,
        cwd: opened.cwd.inferred_native_path_string(),
        platform_os: opened.platform_os,
        executor_version: opened.executor_version,
        reconnect,
        remote_desktop_port: None,
    };
    (opened.cwd, provider)
}

fn check_credentials(expected: &ssh::Authentication, supplied: &Credentials) -> Result<(), String> {
    match (expected, supplied) {
        (ssh::Authentication::Password {}, Credentials::Password { password })
            if !password.is_empty() =>
        {
            Ok(())
        }
        (
            ssh::Authentication::PrivateKeyFile { path },
            Credentials::PrivateKeyFile { path: supplied, .. },
        ) if !path.is_empty() && path == supplied => Ok(()),
        _ => Err("SSH 凭据与确认中的认证方式不匹配".to_owned()),
    }
}

fn checked_port(port: u16) -> Result<NonZeroU16, String> {
    NonZeroU16::new(port).ok_or_else(|| "SSH 端口必须介于 1 和 65535".to_owned())
}
fn pin(identity: &ssh::HostIdentity) -> VerifiedHostKey {
    VerifiedHostKey::Sha256Fingerprint {
        fingerprint: identity.sha256_fingerprint.clone(),
    }
}
fn parse_id(id: &str) -> Result<Uuid, String> {
    Uuid::parse_str(id.trim()).map_err(|_| "SSH 配置 ID 无效".to_owned())
}
fn label(profile: &ssh::ProfileInput) -> String {
    profile
        .display_name
        .clone()
        .unwrap_or_else(|| format!("{}@{}:{}", profile.username, profile.host, profile.port))
}
fn required(value: String, field: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err(format!("{field}不能为空"));
    }
    Ok(value.to_owned())
}
fn error_text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

#[cfg(test)]
#[path = "actions_tests.rs"]
mod tests;

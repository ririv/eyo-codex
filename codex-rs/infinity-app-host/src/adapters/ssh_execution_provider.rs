use anyhow::Context;
use codex_utils_head_tail_buffer::HeadTailBuffer;
use russh::ChannelMsg;
use russh::client;
use russh::keys::HashAlg;
use russh::keys::PrivateKeyWithHashAlg;
use russh::keys::PublicKey;
use std::future::Future;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::time::Duration;
use thiserror::Error;
use tokio::io::copy_bidirectional;
use tokio::net::UnixStream;
use tokio::sync::Mutex as AsyncMutex;

use super::runtime_provider_ssh::SshRuntimeProviderArtifact;
use super::runtime_provider_ssh::SshRuntimeProviderHandle;
use super::runtime_provider_ssh::deploy_and_start_runtime_provider;
use super::ssh_direct_environment::connect_direct_ssh_environment;

const SSH_WAYLAND_OUTPUT_MAX_BYTES: usize = 64 * 1024;

#[derive(Clone, uniffi::Enum)]
pub enum SshAuthentication {
    Password {
        password: String,
    },
    PrivateKeyFile {
        path: String,
        passphrase: Option<String>,
    },
}

impl std::fmt::Debug for SshAuthentication {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Password { .. } => formatter
                .debug_struct("Password")
                .field("password", &"<redacted>")
                .finish(),
            Self::PrivateKeyFile { path, passphrase } => formatter
                .debug_struct("PrivateKeyFile")
                .field("path", path)
                .field("passphrase", &passphrase.as_ref().map(|_| "<redacted>"))
                .finish(),
        }
    }
}

#[derive(Clone, Debug, uniffi::Enum)]
pub enum SshHostKeyVerification {
    KnownHostsFile { path: String },
    Sha256Fingerprint { fingerprint: String },
}

#[derive(Clone, Debug, uniffi::Enum)]
pub enum SshExecutionMode {
    Direct,
    CodexExecServer {
        remote_command: String,
    },
    WaylandForward {
        remote_command: String,
        remote_socket: String,
        local_socket: String,
    },
    RuntimeProvider {
        artifact: SshRuntimeProviderArtifact,
    },
}

#[derive(Debug, uniffi::Record)]
pub struct SshExecutionProviderConfiguration {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub authentication: SshAuthentication,
    pub host_key_verification: SshHostKeyVerification,
    pub mode: SshExecutionMode,
    pub connect_timeout_ms: u64,
    pub keepalive_interval_ms: u64,
    pub keepalive_max: u16,
}

pub struct WaylandForwardHandle {
    // 句柄本身负责延长 SSH 会话生命周期；无需主动读取该字段。
    pub(crate) _session: Arc<AuthenticatedSshSession>,
    pub(crate) keepalive: tokio::task::JoinHandle<WaylandForwardOutcome>,
}

#[derive(Debug)]
pub(crate) enum WaylandForwardTermination {
    ExitStatus(u32),
    ExitSignal(russh::Sig),
    Disconnected,
}

pub(crate) struct WaylandForwardOutcome {
    pub(crate) termination: WaylandForwardTermination,
    output: HeadTailBuffer<SSH_WAYLAND_OUTPUT_MAX_BYTES>,
}

impl WaylandForwardOutcome {
    pub(crate) fn is_failure(&self) -> bool {
        !matches!(self.termination, WaylandForwardTermination::ExitStatus(0))
    }

    pub(crate) fn observed_bytes(&self) -> usize {
        self.output.total_bytes()
    }

    pub(crate) fn omitted_bytes(&self) -> usize {
        self.output.omitted_bytes()
    }

    pub(crate) fn diagnostic_summary(&self) -> String {
        let observed_bytes = self.output.total_bytes();
        let omitted_bytes = self.output.omitted_bytes();
        let bytes = self.output.to_bytes_with_omission_marker();
        let output = String::from_utf8_lossy(&bytes);
        let heading = format!(
            "远端 Wayland 命令结束：{:?}，输出 {observed_bytes} 字节，省略 {omitted_bytes} 字节",
            self.termination
        );
        if output.is_empty() {
            heading
        } else {
            format!("{heading}\n{output}")
        }
    }
}

async fn observe_wayland_command(
    mut channel: russh::Channel<client::Msg>,
) -> WaylandForwardOutcome {
    let mut output = HeadTailBuffer::default();
    let mut termination = WaylandForwardTermination::Disconnected;
    while let Some(message) = channel.wait().await {
        match message {
            ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => {
                output.push_chunk(&data);
            }
            ChannelMsg::ExitStatus { exit_status } => {
                termination = WaylandForwardTermination::ExitStatus(exit_status);
            }
            ChannelMsg::ExitSignal { signal_name, .. } => {
                termination = WaylandForwardTermination::ExitSignal(signal_name);
            }
            ChannelMsg::Close => break,
            _ => {}
        }
    }
    WaylandForwardOutcome {
        termination,
        output,
    }
}

pub enum ConnectedSshExecutionProvider {
    Direct(
        codex_exec_server::ComposedRemoteEnvironment,
        Arc<AuthenticatedSshSession>,
        Arc<russh_sftp::client::SftpSession>,
    ),
    CodexExecServer(
        russh::ChannelStream<russh::client::Msg>,
        Arc<AuthenticatedSshSession>,
    ),
    WaylandForward(WaylandForwardHandle),
    RuntimeProvider(Arc<SshRuntimeProviderHandle>),
}

#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct SshHostKeyInfo {
    pub algorithm: String,
    pub sha256_fingerprint: String,
}

#[derive(Debug, Error)]
pub enum SshExecutionProviderError {
    #[error("invalid SSH execution provider configuration: {0}")]
    InvalidConfiguration(String),
    #[error("SSH connection timed out after {0} ms")]
    ConnectionTimeout(u64),
    #[error("SSH connection failed: {0}")]
    Connection(#[source] anyhow::Error),
    #[error("SSH authentication was rejected for user `{0}`")]
    AuthenticationRejected(String),
    #[error("failed to load SSH private key: {0}")]
    PrivateKey(#[source] russh::keys::Error),
    #[error("failed to open SSH execution channel: {0}")]
    OpenChannel(#[source] russh::Error),
    #[error("failed to start remote exec-server command: {0}")]
    StartRemoteCommand(#[source] russh::Error),
    #[error("failed to prepare direct SSH environment: {0}")]
    DirectEnvironment(#[source] anyhow::Error),
    #[error("SSH server did not present a host key")]
    HostKeyUnavailable,
}

/// Reads the host key presented during SSH negotiation without authenticating a user.
pub async fn inspect_ssh_host_key(
    host: String,
    port: u16,
    connect_timeout_ms: u64,
) -> Result<SshHostKeyInfo, SshExecutionProviderError> {
    validate_connection_target(&host, port, connect_timeout_ms)?;

    let observed = Arc::new(Mutex::new(None));
    let handler = SshHostKeyInspectHandler {
        observed: Arc::clone(&observed),
    };
    let client_configuration = Arc::new(client::Config {
        inactivity_timeout: Some(Duration::from_millis(connect_timeout_ms)),
        nodelay: true,
        ..Default::default()
    });
    let connection = client::connect(client_configuration, (host.as_str(), port), handler);
    let session = tokio::time::timeout(Duration::from_millis(connect_timeout_ms), connection)
        .await
        .map_err(|_| SshExecutionProviderError::ConnectionTimeout(connect_timeout_ms))?
        .map_err(SshExecutionProviderError::Connection)?;
    drop(session);

    observed
        .lock()
        .map_err(|error| SshExecutionProviderError::Connection(anyhow::anyhow!(error.to_string())))?
        .clone()
        .ok_or(SshExecutionProviderError::HostKeyUnavailable)
}

/// Opens a verified SSH provider using the explicitly selected execution mode.
pub async fn connect_ssh_execution_provider(
    configuration: SshExecutionProviderConfiguration,
) -> Result<ConnectedSshExecutionProvider, SshExecutionProviderError> {
    validate_configuration(&configuration)?;
    let timeout_ms = configuration.connect_timeout_ms;
    connection_deadline(timeout_ms, connect_provider_inner(configuration)).await
}

// 截止时间覆盖认证、环境探测和 SFTP 初始化，不只是 TCP/SSH 握手。
async fn connection_deadline<T>(
    timeout_ms: u64,
    operation: impl Future<Output = Result<T, SshExecutionProviderError>>,
) -> Result<T, SshExecutionProviderError> {
    tokio::time::timeout(Duration::from_millis(timeout_ms), operation)
        .await
        .map_err(|_| SshExecutionProviderError::ConnectionTimeout(timeout_ms))?
}

async fn connect_provider_inner(
    configuration: SshExecutionProviderConfiguration,
) -> Result<ConnectedSshExecutionProvider, SshExecutionProviderError> {
    let client_configuration = Arc::new(authenticated_client_configuration(&configuration));

    let SshExecutionProviderConfiguration {
        host,
        port,
        username,
        authentication,
        host_key_verification,
        mode,
        connect_timeout_ms: _,
        keepalive_interval_ms: _,
        keepalive_max: _,
    } = configuration;

    let handler = SshClientHandler {
        host: host.clone(),
        port,
        verification: host_key_verification,
        forward_local_socket: match &mode {
            SshExecutionMode::WaylandForward { local_socket, .. } => Some(local_socket.clone()),
            SshExecutionMode::RuntimeProvider { artifact } => artifact.local_socket.clone(),
            _ => None,
        },
    };
    let connection = client::connect(client_configuration, (host.as_str(), port), handler);
    let mut session = connection
        .await
        .map_err(SshExecutionProviderError::Connection)?;

    let authenticated = match authentication {
        SshAuthentication::Password { password } => session
            .authenticate_password(username.clone(), password)
            .await
            .map_err(|error| SshExecutionProviderError::Connection(error.into()))?
            .success(),
        SshAuthentication::PrivateKeyFile { path, passphrase } => {
            let private_key = russh::keys::load_secret_key(path, passphrase.as_deref())
                .map_err(SshExecutionProviderError::PrivateKey)?;
            let hash_algorithm = session
                .best_supported_rsa_hash()
                .await
                .map_err(|error| SshExecutionProviderError::Connection(error.into()))?
                .flatten();
            session
                .authenticate_publickey(
                    username.clone(),
                    PrivateKeyWithHashAlg::new(Arc::new(private_key), hash_algorithm),
                )
                .await
                .map_err(|error| SshExecutionProviderError::Connection(error.into()))?
                .success()
        }
    };
    if !authenticated {
        return Err(SshExecutionProviderError::AuthenticationRejected(username));
    }

    let session = Arc::new(AuthenticatedSshSession {
        handle: AsyncMutex::new(session),
        mac_screen_sharing: OnceLock::new(),
    });
    match mode {
        SshExecutionMode::Direct => connect_direct_ssh_environment(Arc::clone(&session))
            .await
            .map(|(environment, sftp)| {
                ConnectedSshExecutionProvider::Direct(environment, session, sftp)
            })
            .map_err(SshExecutionProviderError::DirectEnvironment),
        SshExecutionMode::CodexExecServer { remote_command } => {
            let channel = session.open_channel().await?;
            channel
                .exec(true, remote_command)
                .await
                .map_err(SshExecutionProviderError::StartRemoteCommand)?;
            Ok(ConnectedSshExecutionProvider::CodexExecServer(
                channel.into_stream(),
                session,
            ))
        }
        SshExecutionMode::WaylandForward {
            remote_command,
            remote_socket,
            ..
        } => {
            log::debug!(
                "SSH Wayland: requesting remote streamlocal forward socket={remote_socket}"
            );
            session.streamlocal_forward(remote_socket).await?;
            log::debug!("SSH Wayland: remote streamlocal forward accepted");
            log::debug!("SSH Wayland: opening remote session channel");
            let channel = session.open_channel().await?;
            log::debug!("SSH Wayland: remote session channel opened; starting command");
            channel
                .exec(true, remote_command)
                .await
                .map_err(SshExecutionProviderError::StartRemoteCommand)?;
            log::debug!("SSH Wayland: remote command started");
            let keepalive = tokio::spawn(observe_wayland_command(channel));
            Ok(ConnectedSshExecutionProvider::WaylandForward(
                WaylandForwardHandle {
                    _session: session,
                    keepalive,
                },
            ))
        }
        SshExecutionMode::RuntimeProvider { artifact } => {
            deploy_and_start_runtime_provider(session, artifact)
                .await
                .map(ConnectedSshExecutionProvider::RuntimeProvider)
                .map_err(SshExecutionProviderError::DirectEnvironment)
        }
    }
}

fn authenticated_client_configuration(
    configuration: &SshExecutionProviderConfiguration,
) -> client::Config {
    client::Config {
        inactivity_timeout: None,
        keepalive_interval: Some(Duration::from_millis(configuration.keepalive_interval_ms)),
        keepalive_max: usize::from(configuration.keepalive_max),
        nodelay: true,
        ..Default::default()
    }
}

#[derive(Clone, uniffi::Record)]
pub struct MacScreenSharingCredentials {
    pub username: String,
    pub password: String,
}

pub(crate) struct MacScreenSharingLogin {
    desktop_port: u16,
    ssh_host: String,
    ssh_port: u16,
    credentials: MacScreenSharingCredentials,
}

impl MacScreenSharingLogin {
    pub(crate) fn from_configuration(
        port: u16,
        configuration: &SshExecutionProviderConfiguration,
    ) -> Option<Self> {
        let SshAuthentication::Password { password } = &configuration.authentication else {
            return None;
        };
        Some(Self {
            desktop_port: port,
            ssh_host: configuration.host.clone(),
            ssh_port: configuration.port,
            credentials: MacScreenSharingCredentials {
                username: configuration.username.clone(),
                password: password.clone(),
            },
        })
    }
}

pub struct AuthenticatedSshSession {
    handle: AsyncMutex<client::Handle<SshClientHandler>>,
    pub(crate) mac_screen_sharing: OnceLock<MacScreenSharingLogin>,
}

impl AuthenticatedSshSession {
    pub(crate) async fn streamlocal_forward(
        &self,
        remote_socket: String,
    ) -> Result<(), SshExecutionProviderError> {
        self.handle
            .lock()
            .await
            .streamlocal_forward(remote_socket)
            .await
            .map_err(SshExecutionProviderError::OpenChannel)
    }

    pub(crate) async fn open_channel(
        &self,
    ) -> Result<russh::Channel<client::Msg>, SshExecutionProviderError> {
        self.handle
            .lock()
            .await
            .channel_open_session()
            .await
            .map_err(SshExecutionProviderError::OpenChannel)
    }

    #[cfg(unix)]
    pub(crate) fn mac_screen_sharing_credentials(
        &self,
        port: u16,
        profile: &infinity_execution_environments::ssh::ProfileInput,
    ) -> Option<MacScreenSharingCredentials> {
        use infinity_execution_environments::ssh::{Authentication, MacScreenSharingAuth};
        let login = self.mac_screen_sharing.get()?;
        (profile.mac_screen_sharing_auth == MacScreenSharingAuth::ReuseSshPassword
            && matches!(profile.authentication, Authentication::Password {})
            && profile
                .remote_desktop_port
                .is_some_and(|value| value.get() == port)
            && login.desktop_port == port
            && profile.host.eq_ignore_ascii_case(&login.ssh_host)
            && profile.port.get() == login.ssh_port
            && profile.username == login.credentials.username)
            .then(|| login.credentials.clone())
    }

    #[cfg(unix)]
    pub(crate) async fn open_tcp_channel(
        &self,
        host: &str,
        port: u16,
    ) -> Result<russh::Channel<client::Msg>, SshExecutionProviderError> {
        self.handle
            .lock()
            .await
            .channel_open_direct_tcpip(host, u32::from(port), "127.0.0.1", 0)
            .await
            .map_err(SshExecutionProviderError::OpenChannel)
    }

    pub(crate) async fn is_closed(&self) -> bool {
        self.handle.lock().await.is_closed()
    }
}

#[derive(Debug)]
pub(crate) struct SshClientHandler {
    host: String,
    port: u16,
    verification: SshHostKeyVerification,
    forward_local_socket: Option<String>,
}

#[derive(Debug)]
struct SshHostKeyInspectHandler {
    observed: Arc<Mutex<Option<SshHostKeyInfo>>>,
}

impl client::Handler for SshHostKeyInspectHandler {
    type Error = anyhow::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKey,
    ) -> Result<bool, Self::Error> {
        let info = SshHostKeyInfo {
            algorithm: server_public_key.algorithm().as_str().to_string(),
            sha256_fingerprint: server_public_key.fingerprint(HashAlg::Sha256).to_string(),
        };
        *self
            .observed
            .lock()
            .map_err(|error| anyhow::anyhow!(error.to_string()))? = Some(info);
        Ok(true)
    }
}

impl client::Handler for SshClientHandler {
    type Error = anyhow::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKey,
    ) -> Result<bool, Self::Error> {
        match &self.verification {
            SshHostKeyVerification::KnownHostsFile { path } => {
                russh::keys::check_known_hosts_path(&self.host, self.port, server_public_key, path)
                    .with_context(|| format!("failed to verify SSH host key using `{path}`"))
            }
            SshHostKeyVerification::Sha256Fingerprint { fingerprint } => {
                Ok(server_public_key.fingerprint(HashAlg::Sha256).to_string() == *fingerprint)
            }
        }
    }

    fn server_channel_open_forwarded_streamlocal(
        &mut self,
        channel: russh::Channel<client::Msg>,
        _socket_path: &str,
        _session: &mut client::Session,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        log::info!("SSH Wayland forwarded streamlocal channel opened");
        let local_socket = self.forward_local_socket.clone();
        async move {
            let Some(local_socket) = local_socket else {
                log::error!("SSH Wayland forwarded channel opened without a local wire socket");
                return Ok(());
            };
            tokio::spawn(async move {
                let mut remote = channel.into_stream();
                let mut local = UnixStream::connect(&local_socket).await.map_err(|error| {
                    log::error!("SSH Wayland local wire socket connection failed");
                    error
                })?;
                copy_bidirectional(&mut remote, &mut local)
                    .await
                    .map_err(|error| {
                        log::error!("SSH Wayland wire socket relay failed");
                        error
                    })?;
                anyhow::Ok(())
            });
            Ok(())
        }
    }
}

fn validate_configuration(
    configuration: &SshExecutionProviderConfiguration,
) -> Result<(), SshExecutionProviderError> {
    let invalid =
        |message: &str| SshExecutionProviderError::InvalidConfiguration(message.to_string());
    validate_connection_target(
        &configuration.host,
        configuration.port,
        configuration.connect_timeout_ms,
    )?;
    if configuration.username.trim().is_empty() {
        return Err(invalid("username must not be empty"));
    }
    if matches!(
        &configuration.mode,
        SshExecutionMode::CodexExecServer { remote_command } if remote_command.trim().is_empty()
    ) {
        return Err(invalid("remote_command must not be empty"));
    }
    if configuration.keepalive_interval_ms == 0 {
        return Err(invalid("keepalive_interval_ms must be greater than zero"));
    }
    if configuration.keepalive_max == 0 {
        return Err(invalid("keepalive_max must be greater than zero"));
    }
    match &configuration.authentication {
        SshAuthentication::Password { password } if password.is_empty() => {
            return Err(invalid("SSH password must not be empty"));
        }
        SshAuthentication::PrivateKeyFile { path, .. } if path.trim().is_empty() => {
            return Err(invalid("private key path must not be empty"));
        }
        SshAuthentication::Password { .. } | SshAuthentication::PrivateKeyFile { .. } => {}
    }
    match &configuration.host_key_verification {
        SshHostKeyVerification::KnownHostsFile { path } if path.trim().is_empty() => {
            return Err(invalid("known_hosts path must not be empty"));
        }
        SshHostKeyVerification::Sha256Fingerprint { fingerprint }
            if !fingerprint.starts_with("SHA256:") || fingerprint.len() <= "SHA256:".len() =>
        {
            return Err(invalid(
                "host key fingerprint must use the SHA256:<base64> form",
            ));
        }
        SshHostKeyVerification::KnownHostsFile { .. }
        | SshHostKeyVerification::Sha256Fingerprint { .. } => {}
    }
    Ok(())
}

fn validate_connection_target(
    host: &str,
    port: u16,
    connect_timeout_ms: u64,
) -> Result<(), SshExecutionProviderError> {
    let invalid =
        |message: &str| SshExecutionProviderError::InvalidConfiguration(message.to_string());
    if host.trim().is_empty() {
        return Err(invalid("host must not be empty"));
    }
    if port == 0 {
        return Err(invalid("port must be greater than zero"));
    }
    if connect_timeout_ms == 0 {
        return Err(invalid("connect_timeout_ms must be greater than zero"));
    }
    Ok(())
}

#[cfg(test)]
#[path = "ssh_wayland_output_tests.rs"]
mod output_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn deadline_covers_stalled_stages_after_the_handshake() {
        let result = connection_deadline(10, async {
            tokio::task::yield_now().await;
            std::future::pending::<Result<(), SshExecutionProviderError>>().await
        })
        .await;
        assert!(matches!(
            result,
            Err(SshExecutionProviderError::ConnectionTimeout(10))
        ));
    }

    #[tokio::test]
    async fn deadline_preserves_stage_errors() {
        let result: Result<(), _> = connection_deadline(100, async {
            Err(SshExecutionProviderError::AuthenticationRejected(
                "test".into(),
            ))
        })
        .await;
        assert!(matches!(
            result,
            Err(SshExecutionProviderError::AuthenticationRejected(_))
        ));
    }

    fn valid_configuration() -> SshExecutionProviderConfiguration {
        SshExecutionProviderConfiguration {
            host: "executor.example".to_string(),
            port: 22,
            username: "agent".to_string(),
            authentication: SshAuthentication::PrivateKeyFile {
                path: "/tmp/id_ed25519".to_string(),
                passphrase: None,
            },
            host_key_verification: SshHostKeyVerification::Sha256Fingerprint {
                fingerprint: "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_string(),
            },
            mode: SshExecutionMode::CodexExecServer {
                remote_command: "codex exec-server --listen stdio".to_string(),
            },
            connect_timeout_ms: 10_000,
            keepalive_interval_ms: 30_000,
            keepalive_max: 3,
        }
    }

    #[test]
    fn accepts_explicit_verified_configuration() {
        validate_configuration(&valid_configuration()).expect("valid configuration");
    }

    #[test]
    fn accepts_direct_mode_without_remote_command() {
        let mut configuration = valid_configuration();
        configuration.mode = SshExecutionMode::Direct;

        validate_configuration(&configuration).expect("direct configuration");
    }

    #[test]
    fn authenticated_connection_stays_alive_while_idle() {
        let configuration = valid_configuration();

        let client = authenticated_client_configuration(&configuration);

        assert_eq!(client.inactivity_timeout, None);
        assert_eq!(client.keepalive_interval, Some(Duration::from_secs(30)));
        assert_eq!(client.keepalive_max, 3);
    }

    #[test]
    fn rejects_empty_codex_exec_server_command() {
        let mut configuration = valid_configuration();
        configuration.mode = SshExecutionMode::CodexExecServer {
            remote_command: "  ".to_string(),
        };

        assert!(matches!(
            validate_configuration(&configuration),
            Err(SshExecutionProviderError::InvalidConfiguration(_))
        ));
    }

    #[test]
    fn rejects_unverified_fingerprint_form() {
        let mut configuration = valid_configuration();
        configuration.host_key_verification = SshHostKeyVerification::Sha256Fingerprint {
            fingerprint: "accept-any-key".to_string(),
        };

        assert!(matches!(
            validate_configuration(&configuration),
            Err(SshExecutionProviderError::InvalidConfiguration(_))
        ));
    }

    #[test]
    fn authentication_debug_output_redacts_secrets() {
        let authentication = SshAuthentication::Password {
            password: "secret-value".to_string(),
        };

        let output = format!("{authentication:?}");
        assert!(!output.contains("secret-value"));
        assert!(output.contains("<redacted>"));
    }

    #[test]
    fn host_key_inspection_rejects_invalid_connection_targets() {
        assert!(matches!(
            validate_connection_target("", 22, 10_000),
            Err(SshExecutionProviderError::InvalidConfiguration(_))
        ));
        assert!(matches!(
            validate_connection_target("executor.example", 0, 10_000),
            Err(SshExecutionProviderError::InvalidConfiguration(_))
        ));
        assert!(matches!(
            validate_connection_target("executor.example", 22, 0),
            Err(SshExecutionProviderError::InvalidConfiguration(_))
        ));
    }
}

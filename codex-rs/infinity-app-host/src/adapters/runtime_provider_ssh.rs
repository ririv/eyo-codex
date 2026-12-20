//! Linux Runtime Provider 的 SSH 部署、缓存与控制会话。

use anyhow::Context;
use infinity_runtime_provider_protocol::JsonRpcRequest;
use infinity_runtime_provider_protocol::JsonRpcResponse;
use infinity_runtime_provider_protocol::PROTOCOL_VERSION;
use infinity_runtime_provider_protocol::ProviderDescription;
use russh::ChannelMsg;
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::FileAttributes;
use serde::Serialize;
use serde_json::Value;
use sha2::Digest;
use sha2::Sha256;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use tokio::io::AsyncBufReadExt;
use tokio::io::AsyncWriteExt;
use tokio::io::BufStream;
use tokio::sync::Mutex;
use uuid::Uuid;

use super::ssh_execution_provider::AuthenticatedSshSession;

const EXECUTABLE_MODE: u32 = 0o100700;

#[derive(Clone, Debug, Eq, PartialEq, uniffi::Enum)]
pub enum LinuxRuntimeProviderArchitecture {
    X86_64,
    Aarch64,
}

impl LinuxRuntimeProviderArchitecture {
    fn cache_name(&self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64",
            Self::Aarch64 => "aarch64",
        }
    }

    fn accepts_uname(&self, value: &str) -> bool {
        match self {
            Self::X86_64 => value == "x86_64",
            Self::Aarch64 => matches!(value, "aarch64" | "arm64"),
        }
    }
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct SshRuntimeProviderArtifact {
    pub local_path: String,
    pub version: String,
    pub sha256: String,
    pub architecture: LinuxRuntimeProviderArchitecture,
    pub local_socket: Option<String>,
}

pub(crate) struct SshRuntimeProviderHandle {
    // 控制 channel 依赖 SSH session；持有 session 明确表达二者相同的生命周期。
    _session: Arc<AuthenticatedSshSession>,
    control: Mutex<BufStream<russh::ChannelStream<russh::client::Msg>>>,
    next_request_id: AtomicU64,
    pub(crate) description_json: String,
    pub(crate) remote_executable: String,
    pub(crate) local_socket: Option<String>,
}

impl SshRuntimeProviderHandle {
    pub(crate) async fn call<T: Serialize>(
        &self,
        method: &str,
        params: &T,
    ) -> anyhow::Result<Value> {
        if method.trim().is_empty() {
            anyhow::bail!("Runtime Provider 方法不能为空");
        }
        let id = self.next_request_id.fetch_add(1, Ordering::Relaxed);
        let request = JsonRpcRequest::new(id, method, params)
            .context("无法编码 Runtime Provider 请求参数")?;
        let request_bytes =
            serde_json::to_vec(&request).context("无法编码 Runtime Provider 请求")?;
        let mut control = self.control.lock().await;
        control
            .write_all(&request_bytes)
            .await
            .context("无法写入 Runtime Provider 请求")?;
        control
            .write_all(b"\n")
            .await
            .context("无法结束 Runtime Provider 请求行")?;
        control
            .flush()
            .await
            .context("无法刷新 Runtime Provider 请求")?;

        let mut line = String::new();
        let bytes = control
            .read_line(&mut line)
            .await
            .context("无法读取 Runtime Provider 响应")?;
        if bytes == 0 {
            anyhow::bail!("Runtime Provider 在响应前关闭了控制通道");
        }
        let response: JsonRpcResponse =
            serde_json::from_str(&line).context("Runtime Provider 返回了无效 JSON")?;
        if response.id != id {
            anyhow::bail!("Runtime Provider 响应 id 与请求不一致");
        }
        response
            .into_result()
            .map_err(|error| anyhow::anyhow!("Runtime Provider 请求失败：{error}"))
    }

    pub(crate) async fn forward_display_socket(&self, remote_socket: String) -> anyhow::Result<()> {
        let local_socket = self
            .local_socket
            .clone()
            .ok_or_else(|| anyhow::anyhow!("Runtime Provider 未配置本地 Wayland socket"))?;
        if local_socket.trim().is_empty() {
            anyhow::bail!("Runtime Provider 本地 Wayland socket 不能为空");
        }
        self._session
            .streamlocal_forward(remote_socket)
            .await
            .map_err(|error| anyhow::anyhow!(error.to_string()))
    }
}

pub(crate) async fn deploy_and_start_runtime_provider(
    session: Arc<AuthenticatedSshSession>,
    artifact: SshRuntimeProviderArtifact,
) -> anyhow::Result<Arc<SshRuntimeProviderHandle>> {
    validate_artifact(&artifact)?;
    let bytes = tokio::fs::read(&artifact.local_path)
        .await
        .with_context(|| format!("无法读取 Runtime Provider 产物 `{}`", artifact.local_path))?;
    let actual_hash = hex_sha256(&bytes);
    if actual_hash != artifact.sha256 {
        anyhow::bail!(
            "Runtime Provider 本地产物哈希不匹配：期望 {}，实际 {actual_hash}",
            artifact.sha256
        );
    }

    verify_remote_platform(&session, &artifact.architecture).await?;
    let sftp = open_sftp(&session).await?;
    let home = sftp
        .canonicalize(".")
        .await
        .context("无法解析远端用户目录")?;
    let layout = RemoteArtifactLayout::new(&home, &artifact);
    ensure_remote_directories(&sftp, &layout.directories).await?;
    if !cache_matches(&sftp, &layout, &artifact.sha256).await? {
        upload_artifact(&sftp, &layout, &bytes, &artifact.sha256).await?;
    }
    sftp.close().await.context("无法关闭 SFTP 会话")?;

    let channel = session
        .open_channel()
        .await
        .context("无法打开 Runtime Provider 控制通道")?;
    channel
        .exec(true, shell_quote(&layout.executable))
        .await
        .context("无法启动远端 Runtime Provider")?;
    let mut control = BufStream::new(channel.into_stream());
    let description = call_initial_describe(&mut control).await?;
    validate_description(&description, &artifact.architecture)?;
    Ok(Arc::new(SshRuntimeProviderHandle {
        _session: session,
        control: Mutex::new(control),
        next_request_id: AtomicU64::new(2),
        description_json: serde_json::to_string(&description)?,
        remote_executable: layout.executable,
        local_socket: artifact.local_socket,
    }))
}

async fn verify_remote_platform(
    session: &AuthenticatedSshSession,
    architecture: &LinuxRuntimeProviderArchitecture,
) -> anyhow::Result<()> {
    let mut channel = session
        .open_channel()
        .await
        .context("无法打开远端平台探测通道")?;
    channel
        .exec(true, "printf '%s\\n%s\\n' \"$(uname -s)\" \"$(uname -m)\"")
        .await
        .context("无法启动远端平台探测")?;
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut exit_status = None;
    while let Some(message) = channel.wait().await {
        match message {
            ChannelMsg::Data { data } => stdout.extend_from_slice(&data),
            ChannelMsg::ExtendedData { data, .. } => stderr.extend_from_slice(&data),
            ChannelMsg::ExitStatus { exit_status: value } => exit_status = Some(value),
            ChannelMsg::Close => break,
            _ => {}
        }
    }
    if exit_status != Some(0) {
        anyhow::bail!(
            "远端平台探测失败：{}",
            String::from_utf8_lossy(&stderr).trim()
        );
    }
    let output = String::from_utf8(stdout).context("远端平台探测结果不是 UTF-8")?;
    let mut lines = output.lines();
    let os = lines.next().context("远端平台探测缺少操作系统")?;
    let remote_architecture = lines.next().context("远端平台探测缺少架构")?;
    if os != "Linux" {
        anyhow::bail!("Runtime Provider 产物只支持 Linux，远端为 {os}");
    }
    if !architecture.accepts_uname(remote_architecture) {
        anyhow::bail!(
            "Runtime Provider 架构不匹配：产物为 {}，远端为 {remote_architecture}",
            architecture.cache_name()
        );
    }
    Ok(())
}

async fn open_sftp(session: &AuthenticatedSshSession) -> anyhow::Result<SftpSession> {
    let channel = session
        .open_channel()
        .await
        .context("无法打开 Runtime Provider SFTP 通道")?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .context("远端未提供 SFTP 子系统")?;
    SftpSession::new(channel.into_stream())
        .await
        .context("无法初始化 Runtime Provider SFTP 会话")
}

#[derive(Debug, Eq, PartialEq)]
struct RemoteArtifactLayout {
    directories: Vec<String>,
    executable: String,
    hash_marker: String,
}

impl RemoteArtifactLayout {
    fn new(home: &str, artifact: &SshRuntimeProviderArtifact) -> Self {
        let root = join_remote(home, ".cache");
        let infinity = join_remote(&root, "infinity");
        let providers = join_remote(&infinity, "runtime-provider");
        let version = join_remote(&providers, &artifact.version);
        let architecture = join_remote(&version, artifact.architecture.cache_name());
        let immutable = join_remote(&architecture, &artifact.sha256);
        Self {
            directories: vec![
                root,
                infinity,
                providers,
                version,
                architecture,
                immutable.clone(),
            ],
            executable: join_remote(&immutable, "runtime-provider"),
            hash_marker: join_remote(&immutable, "runtime-provider.sha256"),
        }
    }
}

async fn ensure_remote_directories(
    sftp: &SftpSession,
    directories: &[String],
) -> anyhow::Result<()> {
    for directory in directories {
        if !sftp
            .try_exists(directory.clone())
            .await
            .with_context(|| format!("无法检查远端目录 `{directory}`"))?
        {
            sftp.create_dir(directory.clone())
                .await
                .with_context(|| format!("无法创建远端目录 `{directory}`"))?;
        }
    }
    Ok(())
}

async fn cache_matches(
    sftp: &SftpSession,
    layout: &RemoteArtifactLayout,
    sha256: &str,
) -> anyhow::Result<bool> {
    if !sftp
        .try_exists(layout.executable.clone())
        .await
        .context("无法检查远端 Runtime Provider 缓存")?
        || !sftp
            .try_exists(layout.hash_marker.clone())
            .await
            .context("无法检查远端 Runtime Provider 哈希标记")?
    {
        return Ok(false);
    }
    let marker = sftp
        .read(layout.hash_marker.clone())
        .await
        .context("无法读取远端 Runtime Provider 哈希标记")?;
    Ok(marker == format!("{sha256}\n").as_bytes())
}

async fn upload_artifact(
    sftp: &SftpSession,
    layout: &RemoteArtifactLayout,
    bytes: &[u8],
    sha256: &str,
) -> anyhow::Result<()> {
    let suffix = Uuid::new_v4();
    let temporary_executable = format!("{}.upload-{suffix}", layout.executable);
    let temporary_marker = format!("{}.upload-{suffix}", layout.hash_marker);
    write_new_file(sftp, &temporary_executable, bytes).await?;
    sftp.set_metadata(
        temporary_executable.clone(),
        FileAttributes {
            permissions: Some(EXECUTABLE_MODE),
            ..Default::default()
        },
    )
    .await
    .context("无法设置 Runtime Provider 执行权限")?;
    write_new_file(sftp, &temporary_marker, format!("{sha256}\n").as_bytes()).await?;

    remove_if_exists(sftp, &layout.executable).await?;
    remove_if_exists(sftp, &layout.hash_marker).await?;
    sftp.rename(temporary_executable, layout.executable.clone())
        .await
        .context("无法原子发布 Runtime Provider 可执行文件")?;
    sftp.rename(temporary_marker, layout.hash_marker.clone())
        .await
        .context("无法原子发布 Runtime Provider 哈希标记")?;
    Ok(())
}

async fn write_new_file(sftp: &SftpSession, path: &str, bytes: &[u8]) -> anyhow::Result<()> {
    let mut file = sftp
        .create(path.to_string())
        .await
        .with_context(|| format!("无法创建远端临时文件 `{path}`"))?;
    file.write_all(bytes)
        .await
        .with_context(|| format!("无法写入远端临时文件 `{path}`"))?;
    file.sync_all()
        .await
        .with_context(|| format!("无法同步远端临时文件 `{path}`"))?;
    file.close()
        .await
        .with_context(|| format!("无法关闭远端临时文件 `{path}`"))
}

async fn remove_if_exists(sftp: &SftpSession, path: &str) -> anyhow::Result<()> {
    if sftp
        .try_exists(path.to_string())
        .await
        .with_context(|| format!("无法检查远端缓存文件 `{path}`"))?
    {
        sftp.remove_file(path.to_string())
            .await
            .with_context(|| format!("无法移除失效的远端缓存文件 `{path}`"))?;
    }
    Ok(())
}

async fn call_initial_describe(
    control: &mut BufStream<russh::ChannelStream<russh::client::Msg>>,
) -> anyhow::Result<ProviderDescription> {
    let request = JsonRpcRequest::new(1, "provider.describe", &serde_json::json!({}))?;
    let request_bytes = serde_json::to_vec(&request)?;
    control
        .write_all(&request_bytes)
        .await
        .context("无法写入 provider.describe")?;
    control.write_all(b"\n").await?;
    control.flush().await?;
    let mut line = String::new();
    if control.read_line(&mut line).await? == 0 {
        anyhow::bail!("Runtime Provider 在握手前退出");
    }
    let response: JsonRpcResponse =
        serde_json::from_str(&line).context("provider.describe 响应不是 JSON")?;
    if response.id != 1 {
        anyhow::bail!("provider.describe 响应 id 不匹配");
    }
    serde_json::from_value(response.into_result()?)
        .context("provider.describe 结果不符合 Runtime Provider 协议")
}

fn validate_description(
    description: &ProviderDescription,
    architecture: &LinuxRuntimeProviderArchitecture,
) -> anyhow::Result<()> {
    if description.protocol_version != PROTOCOL_VERSION {
        anyhow::bail!(
            "Runtime Provider 协议版本不兼容：期望 {PROTOCOL_VERSION}，实际 {}",
            description.protocol_version
        );
    }
    if !architecture.accepts_uname(&description.architecture) {
        anyhow::bail!(
            "Runtime Provider 报告了错误架构：期望 {}，实际 {}",
            architecture.cache_name(),
            description.architecture
        );
    }
    Ok(())
}

fn validate_artifact(artifact: &SshRuntimeProviderArtifact) -> anyhow::Result<()> {
    if artifact.local_path.trim().is_empty() {
        anyhow::bail!("Runtime Provider 本地产物路径不能为空");
    }
    validate_cache_component("version", &artifact.version)?;
    if artifact.sha256.len() != 64
        || !artifact
            .sha256
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        anyhow::bail!("Runtime Provider sha256 必须是 64 位小写十六进制");
    }
    Ok(())
}

fn validate_cache_component(name: &str, value: &str) -> anyhow::Result<()> {
    if value.is_empty()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        anyhow::bail!("Runtime Provider {name} 只能包含 ASCII 字母、数字、点、下划线和短横线");
    }
    Ok(())
}

fn hex_sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn join_remote(parent: &str, child: &str) -> String {
    format!("{}/{child}", parent.trim_end_matches('/'))
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn artifact() -> SshRuntimeProviderArtifact {
        SshRuntimeProviderArtifact {
            local_path: "/tmp/runtime-provider".to_string(),
            version: "0.2.0-beta.1".to_string(),
            sha256: "a".repeat(64),
            architecture: LinuxRuntimeProviderArchitecture::Aarch64,
            local_socket: None,
        }
    }

    #[test]
    fn builds_immutable_version_architecture_and_hash_cache_path() {
        let layout = RemoteArtifactLayout::new("/home/agent", &artifact());
        assert_eq!(
            layout.executable,
            format!(
                "/home/agent/.cache/infinity/runtime-provider/0.2.0-beta.1/aarch64/{}/runtime-provider",
                "a".repeat(64)
            )
        );
        assert_eq!(
            layout.directories.last().map(String::as_str),
            layout.executable.rsplit_once('/').map(|(parent, _)| parent)
        );
    }

    #[test]
    fn rejects_components_that_can_escape_the_cache_directory() {
        let mut invalid = artifact();
        invalid.version = "../../current".to_string();
        assert!(validate_artifact(&invalid).is_err());
    }

    #[test]
    fn rejects_uppercase_or_short_hashes() {
        let mut invalid = artifact();
        invalid.sha256 = "A".repeat(64);
        assert!(validate_artifact(&invalid).is_err());
        invalid.sha256 = "a".repeat(63);
        assert!(validate_artifact(&invalid).is_err());
    }

    #[test]
    fn quotes_remote_paths_without_exposing_shell_syntax() {
        assert_eq!(
            shell_quote("/home/o'connor/provider"),
            "'/home/o'\\''connor/provider'"
        );
    }

    #[test]
    fn normalizes_linux_architecture_aliases_explicitly() {
        assert!(LinuxRuntimeProviderArchitecture::Aarch64.accepts_uname("aarch64"));
        assert!(LinuxRuntimeProviderArchitecture::Aarch64.accepts_uname("arm64"));
        assert!(!LinuxRuntimeProviderArchitecture::Aarch64.accepts_uname("x86_64"));
    }

    #[test]
    fn hashes_the_exact_artifact_bytes() {
        assert_eq!(
            hex_sha256(b"runtime-provider"),
            "0316536e6457cd75ee8200687e5d2d2006deb03a37f9c53eab1ccb38e7c7358e"
        );
    }
}

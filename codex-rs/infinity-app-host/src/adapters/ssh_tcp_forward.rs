use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::Duration;

use infinity_execution_environments::ssh;
use tokio::net::UnixListener;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use super::ssh_execution_provider::{AuthenticatedSshSession, MacScreenSharingCredentials};
use crate::transport::error::RpcBridgeError;

const CHANNEL_TIMEOUT: Duration = Duration::from_secs(8);

pub(crate) struct MacScreenSharingProfile {
    pub(crate) home: PathBuf,
    pub(crate) store: Arc<ssh::Store>,
    pub(crate) id: uuid::Uuid,
}

#[derive(uniffi::Object)]
pub struct SshTcpForward {
    task: JoinHandle<()>,
    socket_path: PathBuf,
    mac_screen_sharing: Option<(Weak<AuthenticatedSshSession>, u16, MacScreenSharingProfile)>,
}

impl SshTcpForward {
    pub(crate) async fn start(
        session: Arc<AuthenticatedSshSession>,
        host: String,
        port: u16,
        socket_path: PathBuf,
        profile: Option<MacScreenSharingProfile>,
    ) -> Result<Arc<Self>, RpcBridgeError> {
        if host.is_empty()
            || host.len() > 253
            || !host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-_%:".contains(&byte))
            || port == 0
            || !socket_path.is_absolute()
        {
            return Err(RpcBridgeError::Internal("无效的 SSH 转发目标".into()));
        }
        let channel = timeout(CHANNEL_TIMEOUT, session.open_tcp_channel(&host, port))
            .await
            .map_err(|_| RpcBridgeError::Internal("SSH 转发连接超时".into()))?
            .map_err(|error| RpcBridgeError::Internal(error.to_string()))?
            .into_stream();
        let listener = UnixListener::bind(&socket_path)
            .map_err(|error| RpcBridgeError::Internal(error.to_string()))?;
        // 只有配置绑定的远端回环端口才可获取同一次 SSH 登录使用的凭据。
        let mac_screen_sharing = profile
            .filter(|_| host == "127.0.0.1")
            .map(|profile| (Arc::downgrade(&session), port, profile));
        let task = tokio::spawn(async move {
            // 首次打开通道用于探测认证方式，连接时通过同一个 SSH 会话再开一条通道。
            let mut first = Some(channel);
            while let Ok((stream, _)) = listener.accept().await {
                let channel = match first.take() {
                    Some(channel) => channel,
                    None => match timeout(CHANNEL_TIMEOUT, session.open_tcp_channel(&host, port))
                        .await
                    {
                        Ok(Ok(channel)) => channel.into_stream(),
                        _ => continue,
                    },
                };
                let (mut local_reader, mut local_writer) = stream.into_split();
                let (mut remote_reader, mut remote_writer) = tokio::io::split(channel);
                tokio::select! {
                    _ = tokio::io::copy(&mut local_reader, &mut remote_writer) => {}
                    _ = tokio::io::copy(&mut remote_reader, &mut local_writer) => {}
                }
            }
        });
        Ok(Arc::new(Self {
            task,
            socket_path,
            mac_screen_sharing,
        }))
    }
}

#[uniffi::export]
impl SshTcpForward {
    /// Returns credentials only for the authenticated profile's configured loopback desktop.
    pub fn mac_screen_sharing_credentials(&self) -> Option<MacScreenSharingCredentials> {
        let (session, port, profile) = self.mac_screen_sharing.as_ref()?;
        let profile = profile.store.profile(&profile.home, profile.id).ok()?;
        session
            .upgrade()?
            .mac_screen_sharing_credentials(*port, &profile)
    }
}

impl Drop for SshTcpForward {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

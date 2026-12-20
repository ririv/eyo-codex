//! Direct SSH environment assembled from independent process, filesystem, and HTTP services.

mod directory_entry;
mod file_tree;
mod filesystem;
mod http;
mod path;
mod probe;
mod process;
mod process_events;
mod remote_command;

use std::sync::Arc;

use anyhow::Context;
use codex_exec_server::ComposedRemoteEnvironment;
use codex_exec_server::ExecServerError;
use russh_sftp::client::SftpSession;

use super::ssh_execution_provider::AuthenticatedSshSession;
use filesystem::SshDirectFileSystem;
use http::UnsupportedSshHttpClient;
use probe::probe_environment;
use process::SshDirectExecBackend;

pub(super) async fn connect_direct_ssh_environment(
    session: Arc<AuthenticatedSshSession>,
) -> anyhow::Result<(ComposedRemoteEnvironment, Arc<SftpSession>)> {
    let probed = probe_environment(&session).await?;
    let sftp_channel = session.open_channel().await.context("无法打开 SFTP 通道")?;
    sftp_channel
        .request_subsystem(true, "sftp")
        .await
        .context("远端未提供 SFTP 子系统")?;
    let sftp = Arc::new(
        SftpSession::new(sftp_channel.into_stream())
            .await
            .context("无法初始化 SFTP 会话")?,
    );

    Ok((
        ComposedRemoteEnvironment {
            info: probed.info,
            exec_backend: Arc::new(SshDirectExecBackend::new(
                Arc::clone(&session),
                Arc::new(probed.variables),
            )),
            filesystem: Arc::new(SshDirectFileSystem::new(Arc::clone(&sftp))),
            http_client: Arc::new(UnsupportedSshHttpClient),
        },
        sftp,
    ))
}

fn protocol_error(message: impl Into<String>) -> ExecServerError {
    ExecServerError::Protocol(message.into())
}

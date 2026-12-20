//! Remote process lifecycle over SSH session channels.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use codex_exec_server::ExecBackend;
use codex_exec_server::ExecBackendFuture;
use codex_exec_server::ExecParams;
use codex_exec_server::ExecProcess;
use codex_exec_server::ExecProcessEventLog;
use codex_exec_server::ExecProcessEventReceiver;
use codex_exec_server::ExecProcessFuture;
use codex_exec_server::ProcessId;
use codex_exec_server::ProcessSignal;
use codex_exec_server::ReadResponse;
use codex_exec_server::StartedExecProcess;
use codex_exec_server::WriteResponse;
use codex_exec_server::WriteStatus;
use codex_sandboxing::SandboxType;
use russh::ChannelWriteHalf;
use russh::Sig;
use russh::client;
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;
use tokio::sync::Notify;
use tokio::sync::watch;

use super::process_events::ProcessState;
use super::process_events::read_process_channel;
use super::process_events::snapshot_process;
use super::protocol_error;
use super::remote_command::build_remote_command;
use super::remote_command::validate_exec_params;
use crate::adapters::ssh_execution_provider::AuthenticatedSshSession;

const EVENT_CAPACITY: usize = 4096;
const EVENT_BYTES: usize = 1024 * 1024;

pub(super) struct SshDirectExecBackend {
    session: Arc<AuthenticatedSshSession>,
    remote_environment: Arc<HashMap<String, String>>,
}

impl SshDirectExecBackend {
    pub(super) fn new(
        session: Arc<AuthenticatedSshSession>,
        remote_environment: Arc<HashMap<String, String>>,
    ) -> Self {
        Self {
            session,
            remote_environment,
        }
    }
}

impl ExecBackend for SshDirectExecBackend {
    fn start(&self, params: ExecParams) -> ExecBackendFuture<'_> {
        Box::pin(async move {
            validate_exec_params(&params)?;
            if self.session.is_closed().await {
                return Err(protocol_error("SSH 连接已经关闭"));
            }

            let channel = self
                .session
                .open_channel()
                .await
                .map_err(|error| protocol_error(error.to_string()))?;
            if params.tty {
                channel
                    .request_pty(true, "xterm-256color", 80, 24, 0, 0, &[])
                    .await
                    .map_err(|error| protocol_error(format!("无法申请远端终端：{error}")))?;
            }
            channel
                .exec(
                    true,
                    build_remote_command(&params, &self.remote_environment)?,
                )
                .await
                .map_err(|error| protocol_error(format!("无法启动远端命令：{error}")))?;
            if !params.tty && !params.pipe_stdin {
                channel
                    .eof()
                    .await
                    .map_err(|error| protocol_error(format!("无法关闭远端标准输入：{error}")))?;
            }

            let process_id = params.process_id.clone();
            let (reader, writer) = channel.split();
            let (wake_tx, _wake_rx) = watch::channel(0);
            let events = ExecProcessEventLog::new(EVENT_CAPACITY, EVENT_BYTES);
            let state = Arc::new(Mutex::new(ProcessState::default()));
            let output_notify = Arc::new(Notify::new());
            tokio::spawn(read_process_channel(
                reader,
                Arc::clone(&state),
                wake_tx.clone(),
                events.clone(),
                Arc::clone(&output_notify),
                params.tty,
            ));

            Ok(StartedExecProcess {
                process: Arc::new(SshDirectProcess {
                    process_id,
                    writer: Arc::new(writer),
                    state,
                    wake_tx,
                    events,
                    output_notify,
                    stdin_open: params.tty || params.pipe_stdin,
                }),
                sandbox_type: Some(SandboxType::None),
            })
        })
    }
}

struct SshDirectProcess {
    process_id: ProcessId,
    writer: Arc<ChannelWriteHalf<client::Msg>>,
    state: Arc<Mutex<ProcessState>>,
    wake_tx: watch::Sender<u64>,
    events: ExecProcessEventLog,
    output_notify: Arc<Notify>,
    stdin_open: bool,
}

impl ExecProcess for SshDirectProcess {
    fn process_id(&self) -> &ProcessId {
        &self.process_id
    }

    fn subscribe_wake(&self) -> watch::Receiver<u64> {
        self.wake_tx.subscribe()
    }

    fn subscribe_events(&self) -> ExecProcessEventReceiver {
        self.events.subscribe()
    }

    fn read(
        &self,
        after_seq: Option<u64>,
        max_bytes: Option<usize>,
        wait_ms: Option<u64>,
    ) -> ExecProcessFuture<'_, ReadResponse> {
        Box::pin(async move {
            let after_seq = after_seq.unwrap_or(0);
            let max_bytes = max_bytes.unwrap_or(usize::MAX);
            let deadline =
                tokio::time::Instant::now() + Duration::from_millis(wait_ms.unwrap_or_default());
            loop {
                let response =
                    snapshot_process(&self.state, after_seq, max_bytes, max_bytes == usize::MAX)
                        .await;
                let has_terminal_event =
                    response.exited && after_seq < response.next_seq.saturating_sub(1);
                if !response.chunks.is_empty()
                    || response.closed
                    || has_terminal_event
                    || tokio::time::Instant::now() >= deadline
                {
                    return Ok(response);
                }
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    return Ok(response);
                }
                let _ = tokio::time::timeout(remaining, self.output_notify.notified()).await;
            }
        })
    }

    fn write(&self, chunk: Vec<u8>) -> ExecProcessFuture<'_, WriteResponse> {
        Box::pin(async move {
            if !self.stdin_open || self.state.lock().await.closed {
                return Ok(WriteResponse {
                    status: WriteStatus::StdinClosed,
                });
            }
            let mut writer = self.writer.make_writer();
            writer
                .write_all(&chunk)
                .await
                .map_err(|error| protocol_error(format!("写入远端进程失败：{error}")))?;
            writer
                .flush()
                .await
                .map_err(|error| protocol_error(format!("刷新远端进程输入失败：{error}")))?;
            Ok(WriteResponse {
                status: WriteStatus::Accepted,
            })
        })
    }

    fn signal(&self, signal: ProcessSignal) -> ExecProcessFuture<'_, ()> {
        Box::pin(async move {
            let signal = match signal {
                ProcessSignal::Interrupt => Sig::INT,
            };
            self.writer
                .signal(signal)
                .await
                .map_err(|error| protocol_error(format!("发送远端信号失败：{error}")))
        })
    }

    fn terminate(&self) -> ExecProcessFuture<'_, ()> {
        Box::pin(async move {
            self.writer
                .signal(Sig::TERM)
                .await
                .map_err(|error| protocol_error(format!("终止远端进程失败：{error}")))
        })
    }
}

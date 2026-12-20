//! Retained output and pushed lifecycle events for an SSH process.

use std::collections::VecDeque;
use std::sync::Arc;

use codex_exec_server::ByteChunk;
use codex_exec_server::ExecOutputStream;
use codex_exec_server::ExecProcessEvent;
use codex_exec_server::ExecProcessEventLog;
use codex_exec_server::ProcessOutputChunk;
use codex_exec_server::ReadResponse;
use russh::ChannelMsg;
use tokio::sync::Mutex;
use tokio::sync::Notify;
use tokio::sync::watch;

const RETAINED_OUTPUT_BYTES: usize = 1024 * 1024;
const RETAINED_OUTPUT_CHUNKS: usize = 4096;

pub(super) struct ProcessState {
    pub(super) output: VecDeque<ProcessOutputChunk>,
    pub(super) retained_bytes: usize,
    pub(super) next_seq: u64,
    pub(super) exit_code: Option<i32>,
    pub(super) closed: bool,
    pub(super) failure: Option<String>,
}

impl Default for ProcessState {
    fn default() -> Self {
        Self {
            output: VecDeque::new(),
            retained_bytes: 0,
            next_seq: 1,
            exit_code: None,
            closed: false,
            failure: None,
        }
    }
}

pub(super) async fn snapshot_process(
    state: &Mutex<ProcessState>,
    after_seq: u64,
    max_bytes: usize,
    advance_to_latest: bool,
) -> ReadResponse {
    let state = state.lock().await;
    let mut chunks = Vec::new();
    let mut total_bytes = 0;
    let mut next_seq = state.next_seq;
    for chunk in state.output.iter().filter(|chunk| chunk.seq > after_seq) {
        let chunk_len = chunk.chunk.0.len();
        if !chunks.is_empty() && total_bytes + chunk_len > max_bytes {
            break;
        }
        total_bytes += chunk_len;
        chunks.push(chunk.clone());
        next_seq = chunk.seq + 1;
        if total_bytes >= max_bytes {
            break;
        }
    }
    if advance_to_latest {
        next_seq = state.next_seq;
    }
    ReadResponse {
        chunks,
        next_seq,
        exited: state.exit_code.is_some(),
        exit_code: state.exit_code,
        closed: state.closed,
        failure: state.failure.clone(),
        sandbox_denied: false,
    }
}

pub(super) async fn read_process_channel(
    mut reader: russh::ChannelReadHalf,
    state: Arc<Mutex<ProcessState>>,
    wake_tx: watch::Sender<u64>,
    events: ExecProcessEventLog,
    output_notify: Arc<Notify>,
    tty: bool,
) {
    while let Some(message) = reader.wait().await {
        match message {
            ChannelMsg::Data { data } => {
                publish_output(
                    &state,
                    &wake_tx,
                    &events,
                    &output_notify,
                    if tty {
                        ExecOutputStream::Pty
                    } else {
                        ExecOutputStream::Stdout
                    },
                    data.to_vec(),
                )
                .await;
            }
            ChannelMsg::ExtendedData { data, .. } => {
                publish_output(
                    &state,
                    &wake_tx,
                    &events,
                    &output_notify,
                    ExecOutputStream::Stderr,
                    data.to_vec(),
                )
                .await;
            }
            ChannelMsg::ExitStatus { exit_status } => {
                let mut state = state.lock().await;
                state.exit_code = Some(exit_status as i32);
                let seq = state.next_seq;
                state.next_seq += 1;
                let _ = wake_tx.send(seq);
                events.publish(ExecProcessEvent::Exited {
                    seq,
                    exit_code: exit_status as i32,
                    sandbox_denied: Some(false),
                });
                output_notify.notify_waiters();
            }
            ChannelMsg::ExitSignal {
                signal_name,
                error_message,
                ..
            } => {
                let failure = format!("远端进程因信号 {signal_name:?} 退出：{error_message}");
                let mut state = state.lock().await;
                state.exit_code = Some(128);
                state.failure = Some(failure.clone());
                let seq = state.next_seq;
                state.next_seq += 1;
                let _ = wake_tx.send(seq);
                events.publish(ExecProcessEvent::Failed(failure));
                events.publish(ExecProcessEvent::Exited {
                    seq,
                    exit_code: 128,
                    sandbox_denied: Some(false),
                });
                output_notify.notify_waiters();
            }
            ChannelMsg::Close => break,
            ChannelMsg::Eof
            | ChannelMsg::Success
            | ChannelMsg::Failure
            | ChannelMsg::WindowAdjusted { .. }
            | ChannelMsg::XonXoff { .. }
            | ChannelMsg::Open { .. }
            | ChannelMsg::RequestPty { .. }
            | ChannelMsg::RequestShell { .. }
            | ChannelMsg::Exec { .. }
            | ChannelMsg::Signal { .. }
            | ChannelMsg::RequestSubsystem { .. }
            | ChannelMsg::RequestX11 { .. }
            | ChannelMsg::SetEnv { .. }
            | ChannelMsg::WindowChange { .. }
            | ChannelMsg::AgentForward { .. }
            | ChannelMsg::OpenFailure(_) => {}
            _ => {}
        }
    }

    let mut state = state.lock().await;
    if state.exit_code.is_none() {
        let failure = "SSH 进程通道在返回退出状态前关闭".to_string();
        state.exit_code = Some(255);
        state.failure = Some(failure.clone());
        events.publish(ExecProcessEvent::Failed(failure));
    }
    state.closed = true;
    let seq = state.next_seq;
    state.next_seq += 1;
    let _ = wake_tx.send(seq);
    events.publish(ExecProcessEvent::Closed { seq });
    output_notify.notify_waiters();
}

async fn publish_output(
    state: &Mutex<ProcessState>,
    wake_tx: &watch::Sender<u64>,
    events: &ExecProcessEventLog,
    output_notify: &Notify,
    stream: ExecOutputStream,
    bytes: Vec<u8>,
) {
    let mut state = state.lock().await;
    let seq = state.next_seq;
    state.next_seq += 1;
    state.retained_bytes += bytes.len();
    let chunk = ProcessOutputChunk {
        seq,
        stream,
        chunk: ByteChunk(bytes.into()),
    };
    state.output.push_back(chunk.clone());
    while state.retained_bytes > RETAINED_OUTPUT_BYTES
        || state.output.len() > RETAINED_OUTPUT_CHUNKS
    {
        let Some(evicted) = state.output.pop_front() else {
            break;
        };
        state.retained_bytes = state.retained_bytes.saturating_sub(evicted.chunk.0.len());
    }
    let _ = wake_tx.send(seq);
    events.publish(ExecProcessEvent::Output(chunk));
    output_notify.notify_waiters();
}

#[cfg(test)]
#[path = "process_events_tests.rs"]
mod tests;

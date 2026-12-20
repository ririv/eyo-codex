use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;

use codex_code_mode_protocol::CellId;
use codex_code_mode_protocol::CodeModeNestedToolCall;
use codex_code_mode_protocol::CodeModeSession;
use codex_code_mode_protocol::CodeModeSessionCellExecutionLimits;
use codex_code_mode_protocol::CodeModeSessionDelegate;
use codex_code_mode_protocol::CodeModeSessionProvider;
use codex_code_mode_protocol::CodeModeSessionProviderFuture;
use codex_code_mode_protocol::CodeModeSessionResultFuture;
use codex_code_mode_protocol::ExecuteRequest;
use codex_code_mode_protocol::RuntimeResponse;
use codex_code_mode_protocol::StartedCell;
use codex_code_mode_protocol::TerminateRequest;
use codex_code_mode_protocol::WaitOutcome;
use codex_code_mode_protocol::WaitRequest;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value as JsonValue;
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

/// 原生宿主只负责传输消息，不定义 session、cell 或工具调度语义。
pub trait WebViewCodeModeTransport: Send + Sync {
    fn dispatch(&self, message_json: String);
}

pub const RUNTIME_HTML: &str = include_str!("../webview/index.html");
pub const HOST_JS: &str = include_str!("../webview/host.js");
pub const WORKER_JS: &str = include_str!("../webview/worker.js");

const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);
const OBSERVE_GRACE: Duration = Duration::from_secs(5);

/// 将上游 Code Mode session 连接到宿主持有的专用 WebView 执行器。
pub struct WebViewCodeModeSessionProvider {
    transport: Arc<PlatformTransport>,
    next_session_id: AtomicU64,
}

impl WebViewCodeModeSessionProvider {
    pub fn new(callback: Arc<dyn WebViewCodeModeTransport>) -> Self {
        Self {
            transport: Arc::new(PlatformTransport::new(callback)),
            next_session_id: AtomicU64::new(1),
        }
    }

    pub fn attach_runtime(&self, runtime: Handle) {
        self.transport.attach_runtime(runtime);
    }

    pub fn accept_message(&self, message_json: &str) -> Result<(), String> {
        self.transport.accept_message(message_json)
    }
}

impl CodeModeSessionProvider for WebViewCodeModeSessionProvider {
    fn create_session(&self) -> CodeModeSessionProviderFuture<'_> {
        self.create_session_with_limits(CodeModeSessionCellExecutionLimits::default())
    }

    fn create_session_with_limits<'a>(
        &'a self,
        limits: CodeModeSessionCellExecutionLimits,
    ) -> CodeModeSessionProviderFuture<'a> {
        if limits.max_heap_size_bytes.is_some() {
            return Box::pin(async {
                Err("WebView Code Mode 不支持逐 cell 的堆内存上限".to_string())
            });
        }
        let session_id = format!(
            "webview-session-{}",
            self.next_session_id.fetch_add(1, Ordering::Relaxed)
        );
        let transport = Arc::clone(&self.transport);
        Box::pin(async move {
            let response = transport
                .request(
                    PlatformCommand::OpenSession {
                        session_id: session_id.clone(),
                        limits: PlatformExecutionLimits::from(limits),
                    },
                    OPEN_TIMEOUT,
                )
                .await;
            match response {
                Ok(PlatformResponse::SessionOpened) => Ok(Arc::new(PlatformCodeModeSession {
                    session_id,
                    transport,
                    next_cell_id: AtomicU64::new(1),
                    closed: AtomicBool::new(false),
                })
                    as Arc<dyn CodeModeSession>),
                Ok(other) => {
                    transport.remove_session(&session_id);
                    Err(format!("unexpected Code Mode open response: {other:?}"))
                }
                Err(error) => {
                    transport.remove_session(&session_id);
                    Err(error)
                }
            }
        })
    }
}

struct PlatformCodeModeSession {
    session_id: String,
    transport: Arc<PlatformTransport>,
    next_cell_id: AtomicU64,
    closed: AtomicBool,
}

impl PlatformCodeModeSession {
    fn ensure_open(&self) -> Result<(), String> {
        if self.closed.load(Ordering::Acquire) {
            Err("Code Mode session is closed".to_string())
        } else {
            Ok(())
        }
    }
}

impl CodeModeSession for PlatformCodeModeSession {
    fn execute<'a>(
        &'a self,
        request: ExecuteRequest,
        delegate: Arc<dyn CodeModeSessionDelegate>,
        preempt: Option<CancellationToken>,
    ) -> CodeModeSessionResultFuture<'a, StartedCell> {
        Box::pin(async move {
            self.ensure_open()?;
            let cell_id = CellId::new(format!(
                "cell-{}",
                self.next_cell_id.fetch_add(1, Ordering::Relaxed)
            ));
            let timeout = Duration::from_millis(request.yield_time_ms.unwrap_or(10_000))
                .saturating_add(OBSERVE_GRACE);
            self.transport
                .register_cell(self.session_id.clone(), cell_id.clone(), delegate)?;
            let pending = match self.transport.begin_request(PlatformCommand::Execute {
                session_id: self.session_id.clone(),
                cell_id: cell_id.clone(),
                request,
            }) {
                Ok(pending) => pending,
                Err(error) => {
                    self.transport.close_cell(&self.session_id, &cell_id);
                    return Err(error);
                }
            };
            let transport = Arc::clone(&self.transport);
            let response_cell_id = cell_id.clone();
            let session_id = self.session_id.clone();
            Ok(StartedCell::from_future(cell_id, async move {
                match transport
                    .await_observation(
                        pending,
                        timeout,
                        session_id,
                        response_cell_id.clone(),
                        preempt,
                    )
                    .await?
                {
                    PlatformResponse::Runtime { response } => Ok(response),
                    other => Err(format!(
                        "unexpected Code Mode execute response for {response_cell_id}: {other:?}"
                    )),
                }
            }))
        })
    }

    fn wait<'a>(
        &'a self,
        request: WaitRequest,
        preempt: Option<CancellationToken>,
    ) -> CodeModeSessionResultFuture<'a, WaitOutcome> {
        Box::pin(async move {
            self.ensure_open()?;
            let timeout =
                Duration::from_millis(request.yield_time_ms).saturating_add(OBSERVE_GRACE);
            let cell_id = request.cell_id.clone();
            let pending = self.transport.begin_request(PlatformCommand::Wait {
                session_id: self.session_id.clone(),
                request,
            })?;
            match self
                .transport
                .await_observation(pending, timeout, self.session_id.clone(), cell_id, preempt)
                .await?
            {
                PlatformResponse::Wait { outcome } => Ok(outcome),
                other => Err(format!("unexpected Code Mode wait response: {other:?}")),
            }
        })
    }

    fn terminate<'a>(
        &'a self,
        request: TerminateRequest,
    ) -> CodeModeSessionResultFuture<'a, WaitOutcome> {
        Box::pin(async move {
            self.ensure_open()?;
            match self
                .transport
                .request(
                    PlatformCommand::Terminate {
                        session_id: self.session_id.clone(),
                        // 输出 token 上限只适用于 Server 模式；这里是 Client 模式。
                        cell_id: request.cell_id,
                    },
                    CONTROL_TIMEOUT,
                )
                .await?
            {
                PlatformResponse::Wait { outcome } => Ok(outcome),
                other => Err(format!(
                    "unexpected Code Mode terminate response: {other:?}"
                )),
            }
        })
    }

    fn shutdown<'a>(&'a self) -> CodeModeSessionResultFuture<'a, ()> {
        Box::pin(async move {
            if self.closed.swap(true, Ordering::AcqRel) {
                return Ok(());
            }
            let result = self
                .transport
                .request(
                    PlatformCommand::Shutdown {
                        session_id: self.session_id.clone(),
                    },
                    CONTROL_TIMEOUT,
                )
                .await;
            self.transport.remove_session(&self.session_id);
            match result? {
                PlatformResponse::SessionShutdown => Ok(()),
                other => Err(format!("unexpected Code Mode shutdown response: {other:?}")),
            }
        })
    }
}

struct PendingRequest {
    request_id: String,
    receiver: oneshot::Receiver<Result<PlatformResponse, String>>,
}

#[derive(Clone)]
struct CellDelegate {
    delegate: Arc<dyn CodeModeSessionDelegate>,
    cancellation: CancellationToken,
}

struct PlatformTransport {
    callback: Arc<dyn WebViewCodeModeTransport>,
    runtime: Mutex<Option<Handle>>,
    delegates: Mutex<HashMap<(String, CellId), CellDelegate>>,
    pending: Mutex<HashMap<String, oneshot::Sender<Result<PlatformResponse, String>>>>,
    next_request_id: AtomicU64,
}

impl PlatformTransport {
    fn new(callback: Arc<dyn WebViewCodeModeTransport>) -> Self {
        Self {
            callback,
            runtime: Mutex::new(None),
            delegates: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
            next_request_id: AtomicU64::new(1),
        }
    }

    fn attach_runtime(&self, runtime: Handle) {
        *self
            .runtime
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(runtime);
    }

    fn register_cell(
        &self,
        session_id: String,
        cell_id: CellId,
        delegate: Arc<dyn CodeModeSessionDelegate>,
    ) -> Result<(), String> {
        let mut delegates = self
            .delegates
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match delegates.entry((session_id, cell_id)) {
            std::collections::hash_map::Entry::Occupied(_) => {
                Err("duplicate Code Mode cell id".to_string())
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(CellDelegate {
                    delegate,
                    cancellation: CancellationToken::new(),
                });
                Ok(())
            }
        }
    }

    fn remove_session(&self, session_id: &str) {
        let mut delegates = self
            .delegates
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // 先快照待移除的键，再修改映射；关闭回调必须在释放锁之后调用。
        let cell_ids = delegates
            .keys()
            .filter(|(id, _)| id == session_id)
            .cloned()
            .collect::<Vec<_>>();
        let mut closed = Vec::with_capacity(cell_ids.len());
        for key in cell_ids {
            if let Some(binding) = delegates.remove(&key) {
                closed.push((key.1, binding));
            }
        }
        drop(delegates);
        for (cell_id, binding) in closed {
            binding.cancellation.cancel();
            binding.delegate.cell_closed(&cell_id);
        }
    }

    fn close_cell(&self, session_id: &str, cell_id: &CellId) {
        let binding = self
            .delegates
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&(session_id.to_owned(), cell_id.clone()));
        if let Some(binding) = binding {
            binding.cancellation.cancel();
            binding.delegate.cell_closed(cell_id);
        }
    }

    fn begin_request(&self, command: PlatformCommand) -> Result<PendingRequest, String> {
        let request_id = format!(
            "android-request-{}",
            self.next_request_id.fetch_add(1, Ordering::Relaxed)
        );
        let (sender, receiver) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(request_id.clone(), sender);
        let message = PlatformOutboundMessage::Request {
            request_id: request_id.clone(),
            command,
        };
        let message_json = match serde_json::to_string(&message) {
            Ok(message_json) => message_json,
            Err(error) => {
                self.pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&request_id);
                return Err(error.to_string());
            }
        };
        self.callback.dispatch(message_json);
        Ok(PendingRequest {
            request_id,
            receiver,
        })
    }

    async fn request(
        &self,
        command: PlatformCommand,
        timeout: Duration,
    ) -> Result<PlatformResponse, String> {
        let pending = self.begin_request(command)?;
        self.await_response(pending, timeout).await
    }

    async fn await_response(
        &self,
        pending: PendingRequest,
        timeout: Duration,
    ) -> Result<PlatformResponse, String> {
        match tokio::time::timeout(timeout, pending.receiver).await {
            Ok(Ok(response)) => response,
            Ok(Err(_)) => Err("Code Mode platform response channel closed".to_string()),
            Err(_) => {
                self.pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&pending.request_id);
                Err(format!(
                    "Code Mode platform request {} timed out",
                    pending.request_id
                ))
            }
        }
    }

    async fn await_observation(
        &self,
        pending: PendingRequest,
        timeout: Duration,
        session_id: String,
        cell_id: CellId,
        preempt: Option<CancellationToken>,
    ) -> Result<PlatformResponse, String> {
        let request_id = pending.request_id.clone();
        let response = self.await_response(pending, timeout);
        tokio::pin!(response);
        if let Some(preempt) = preempt {
            tokio::select! {
                result = &mut response => return result,
                _ = preempt.cancelled() => {
                    // 只结束这次前台观察，cell 和它的工具委托仍然存活。
                    let message = PlatformOutboundMessage::YieldObservation { session_id, cell_id, request_id };
                    self.callback.dispatch(serde_json::to_string(&message).map_err(|error| error.to_string())?);
                }
            }
        }
        response.await
    }

    fn accept_message(&self, message_json: &str) -> Result<(), String> {
        let message: PlatformInboundMessage =
            serde_json::from_str(message_json).map_err(|error| error.to_string())?;
        match message {
            PlatformInboundMessage::Response {
                request_id,
                response,
            } => self.complete_request(request_id, Ok(response))?,
            PlatformInboundMessage::Error {
                request_id,
                error_text,
            } => self.complete_request(request_id, Err(error_text))?,
            PlatformInboundMessage::InvokeTool {
                session_id,
                invocation,
            } => self.spawn_tool_call(session_id, invocation)?,
            PlatformInboundMessage::Notify {
                session_id,
                call_id,
                cell_id,
                text,
            } => self.spawn_notification(session_id, call_id, cell_id, text)?,
            PlatformInboundMessage::CellClosed {
                session_id,
                cell_id,
            } => self.close_cell(&session_id, &cell_id),
            PlatformInboundMessage::RuntimeFailed { error_text } => self.fail_all(error_text),
        }
        Ok(())
    }

    fn complete_request(
        &self,
        request_id: String,
        response: Result<PlatformResponse, String>,
    ) -> Result<(), String> {
        let sender = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&request_id)
            .ok_or_else(|| format!("unknown Code Mode request id: {request_id}"))?;
        let _ = sender.send(response);
        Ok(())
    }

    fn delegate(&self, session_id: &str, cell_id: &CellId) -> Result<CellDelegate, String> {
        self.delegates
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&(session_id.to_owned(), cell_id.clone()))
            .cloned()
            .ok_or_else(|| format!("unknown Code Mode cell: {session_id}/{cell_id}"))
    }

    fn runtime(&self) -> Result<Handle, String> {
        self.runtime
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .ok_or_else(|| "Code Mode platform runtime is not attached".to_string())
    }

    fn spawn_tool_call(
        &self,
        session_id: String,
        invocation: CodeModeNestedToolCall,
    ) -> Result<(), String> {
        let binding = self.delegate(&session_id, &invocation.cell_id)?;
        let callback = Arc::clone(&self.callback);
        self.runtime()?.spawn(async move {
            let cell_id = invocation.cell_id.clone();
            let runtime_tool_call_id = invocation.runtime_tool_call_id.clone();
            let result = binding
                .delegate
                .invoke_tool(invocation, binding.cancellation)
                .await;
            let message = match result {
                Ok(result) => PlatformOutboundMessage::ToolResult {
                    session_id,
                    cell_id,
                    runtime_tool_call_id,
                    result: result.into_json(),
                },
                Err(error_text) => PlatformOutboundMessage::ToolError {
                    session_id,
                    cell_id,
                    runtime_tool_call_id,
                    error_text,
                },
            };
            if let Ok(message_json) = serde_json::to_string(&message) {
                callback.dispatch(message_json);
            }
        });
        Ok(())
    }

    fn spawn_notification(
        &self,
        session_id: String,
        call_id: String,
        cell_id: CellId,
        text: String,
    ) -> Result<(), String> {
        let binding = self.delegate(&session_id, &cell_id)?;
        self.runtime()?.spawn(async move {
            let _ = binding
                .delegate
                .notify(call_id, cell_id, text, binding.cancellation)
                .await;
        });
        Ok(())
    }

    fn fail_all(&self, error_text: String) {
        let pending = std::mem::take(
            &mut *self
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for sender in pending.into_values() {
            let _ = sender.send(Err(error_text.clone()));
        }
        let delegates = std::mem::take(
            &mut *self
                .delegates
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for ((_, cell_id), binding) in delegates {
            binding.cancellation.cancel();
            binding.delegate.cell_closed(&cell_id);
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum PlatformOutboundMessage {
    YieldObservation {
        session_id: String,
        cell_id: CellId,
        request_id: String,
    },
    Request {
        request_id: String,
        command: PlatformCommand,
    },
    ToolResult {
        session_id: String,
        cell_id: CellId,
        runtime_tool_call_id: String,
        result: JsonValue,
    },
    ToolError {
        session_id: String,
        cell_id: CellId,
        runtime_tool_call_id: String,
        error_text: String,
    },
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum PlatformCommand {
    OpenSession {
        session_id: String,
        limits: PlatformExecutionLimits,
    },
    Execute {
        session_id: String,
        cell_id: CellId,
        request: ExecuteRequest,
    },
    Wait {
        session_id: String,
        request: WaitRequest,
    },
    Terminate {
        session_id: String,
        cell_id: CellId,
    },
    Shutdown {
        session_id: String,
    },
}

#[derive(Debug, Serialize)]
struct PlatformExecutionLimits {
    max_yield_time_ms: Option<u64>,
    max_heap_size_bytes: Option<usize>,
}

impl From<CodeModeSessionCellExecutionLimits> for PlatformExecutionLimits {
    fn from(value: CodeModeSessionCellExecutionLimits) -> Self {
        Self {
            max_yield_time_ms: value.max_yield_time_ms,
            max_heap_size_bytes: value.max_heap_size_bytes,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum PlatformInboundMessage {
    Response {
        request_id: String,
        response: PlatformResponse,
    },
    Error {
        request_id: String,
        error_text: String,
    },
    InvokeTool {
        session_id: String,
        invocation: CodeModeNestedToolCall,
    },
    Notify {
        session_id: String,
        call_id: String,
        cell_id: CellId,
        text: String,
    },
    CellClosed {
        session_id: String,
        cell_id: CellId,
    },
    RuntimeFailed {
        error_text: String,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum PlatformResponse {
    SessionOpened,
    Runtime { response: RuntimeResponse },
    Wait { outcome: WaitOutcome },
    SessionShutdown,
}

#[cfg(test)]
#[path = "webview_tests.rs"]
mod tests;

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use codex_code_mode_protocol::CellId;
use codex_code_mode_protocol::CodeModeNestedToolCall;
use codex_code_mode_protocol::CodeModeSessionDelegate;
use codex_code_mode_protocol::CodeModeSessionProvider;
use codex_code_mode_protocol::CodeModeToolKind;
use codex_code_mode_protocol::CodeModeToolResult;
use codex_code_mode_protocol::ExecuteRequest;
use codex_code_mode_protocol::NoopCodeModeSessionDelegate;
use codex_code_mode_protocol::NotificationFuture;
use codex_code_mode_protocol::ToolInvocationFuture;
use pretty_assertions::assert_eq;
use serde_json::Value as JsonValue;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::PlatformCommand;
use super::PlatformTransport;
use super::WebViewCodeModeSessionProvider;
use super::WebViewCodeModeTransport;

struct RecordingCallback {
    messages: mpsc::UnboundedSender<String>,
}

impl WebViewCodeModeTransport for RecordingCallback {
    fn dispatch(&self, message_json: String) {
        let _ = self.messages.send(message_json);
    }
}

#[tokio::test]
async fn platform_session_preserves_execute_and_shutdown_lifecycle() {
    let (message_tx, mut message_rx) = mpsc::unbounded_channel();
    let provider = Arc::new(WebViewCodeModeSessionProvider::new(Arc::new(
        RecordingCallback {
            messages: message_tx,
        },
    )));
    provider.attach_runtime(tokio::runtime::Handle::current());

    let create_provider = Arc::clone(&provider);
    let create = tokio::spawn(async move { create_provider.create_session().await });
    let open = next_message(&mut message_rx).await;
    assert_eq!(open["command"]["kind"], "open_session");
    provider
        .accept_message(
            &serde_json::json!({
                "kind": "response",
                "request_id": open["request_id"],
                "response": { "kind": "session_opened" }
            })
            .to_string(),
        )
        .expect("open response should be accepted");
    let session = create
        .await
        .expect("create task should join")
        .expect("session should open");

    let started = session
        .execute(
            ExecuteRequest {
                tool_call_id: "call-1".to_string(),
                enabled_tools: Vec::new(),
                source: "text(42)".to_string(),
                yield_time_ms: Some(100),
                max_output_tokens: Some(1000),
            },
            Arc::new(NoopCodeModeSessionDelegate),
            None,
        )
        .await
        .expect("cell should start");
    let execute = next_message(&mut message_rx).await;
    assert_eq!(execute["command"]["kind"], "execute");
    assert_eq!(execute["command"]["cell_id"], "cell-1");
    provider
        .accept_message(
            &serde_json::json!({
                "kind": "response",
                "request_id": execute["request_id"],
                "response": {
                    "kind": "runtime",
                    "response": {
                        "Result": {
                            "cell_id": "cell-1",
                            "content_items": [{"type": "input_text", "text": "42"}],
                            "error_text": null,
                            "code_mode_host_duration": null
                        }
                    }
                }
            })
            .to_string(),
        )
        .expect("execute response should be accepted");
    let response = started
        .initial_response()
        .await
        .expect("runtime response should arrive");
    assert_eq!(
        serde_json::to_value(response).expect("response should serialize"),
        serde_json::json!({
            "Result": {
                "cell_id": "cell-1",
                "content_items": [{"type": "input_text", "text": "42"}],
                "error_text": null
            }
        })
    );

    let shutdown_session = Arc::clone(&session);
    let shutdown = tokio::spawn(async move { shutdown_session.shutdown().await });
    let close = next_message(&mut message_rx).await;
    assert_eq!(close["command"]["kind"], "shutdown");
    provider
        .accept_message(
            &serde_json::json!({
                "kind": "response",
                "request_id": close["request_id"],
                "response": { "kind": "session_shutdown" }
            })
            .to_string(),
        )
        .expect("shutdown response should be accepted");
    shutdown
        .await
        .expect("shutdown task should join")
        .expect("session should close");
}

async fn next_message(messages: &mut mpsc::UnboundedReceiver<String>) -> JsonValue {
    let message = tokio::time::timeout(Duration::from_secs(2), messages.recv())
        .await
        .expect("platform message should arrive before timeout")
        .expect("platform message should arrive");
    serde_json::from_str(&message).expect("platform message should be valid JSON")
}

#[derive(Default)]
struct TrackingDelegate {
    notifications: Mutex<Vec<String>>,
    closed: Mutex<Vec<CellId>>,
}

impl CodeModeSessionDelegate for TrackingDelegate {
    fn invoke_tool<'a>(
        &'a self,
        _invocation: CodeModeNestedToolCall,
        _cancellation_token: CancellationToken,
    ) -> ToolInvocationFuture<'a> {
        Box::pin(async {
            Ok(CodeModeToolResult::McpCallToolResult(serde_json::json!({
                "content": [{"type": "text", "text": "nested result"}]
            })))
        })
    }

    fn notify<'a>(
        &'a self,
        _call_id: String,
        _cell_id: CellId,
        text: String,
        _cancellation_token: CancellationToken,
    ) -> NotificationFuture<'a> {
        Box::pin(async move {
            self.notifications.lock().unwrap().push(text);
            Ok(())
        })
    }

    fn cell_closed(&self, cell_id: &CellId) {
        self.closed.lock().unwrap().push(cell_id.clone());
    }
}

#[tokio::test]
async fn nested_tool_passes_full_json_to_the_worker() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let transport = PlatformTransport::new(Arc::new(RecordingCallback { messages: tx }));
    transport.attach_runtime(tokio::runtime::Handle::current());
    let cell_id = CellId::new("cell-1".into());
    transport
        .register_cell("session".into(), cell_id.clone(), Arc::new(TrackingDelegate::default()))
        .unwrap();
    transport
        .spawn_tool_call(
            "session".into(),
            CodeModeNestedToolCall {
                cell_id,
                runtime_tool_call_id: "tool-1".into(),
                tool_name: serde_json::from_value(serde_json::json!({"name": "probe"})).unwrap(),
                tool_kind: CodeModeToolKind::Function,
                input: None,
            },
        )
        .unwrap();
    let message = next_message(&mut rx).await;
    assert_eq!(message["kind"], "tool_result");
    assert_eq!(message["runtime_tool_call_id"], "tool-1");
    assert_eq!(
        message["result"],
        serde_json::json!({"content": [{"type": "text", "text": "nested result"}]})
    );
}

#[tokio::test]
async fn delegates_are_owned_by_cells_and_close_independently() {
    let (tx, _rx) = mpsc::unbounded_channel();
    let transport = PlatformTransport::new(Arc::new(RecordingCallback { messages: tx }));
    let first = Arc::new(TrackingDelegate::default());
    let second = Arc::new(TrackingDelegate::default());
    let cell1 = CellId::new("cell-1".into());
    let cell2 = CellId::new("cell-2".into());
    transport
        .register_cell("session".into(), cell1.clone(), first.clone())
        .unwrap();
    transport
        .register_cell("session".into(), cell2.clone(), second.clone())
        .unwrap();
    let binding1 = transport.delegate("session", &cell1).unwrap();
    let binding2 = transport.delegate("session", &cell2).unwrap();
    binding1
        .delegate
        .notify(
            "call-1".into(),
            cell1.clone(),
            "first".into(),
            binding1.cancellation.clone(),
        )
        .await
        .unwrap();
    binding2
        .delegate
        .notify(
            "call-2".into(),
            cell2.clone(),
            "second".into(),
            binding2.cancellation.clone(),
        )
        .await
        .unwrap();
    assert_eq!(*first.notifications.lock().unwrap(), vec!["first"]);
    assert_eq!(*second.notifications.lock().unwrap(), vec!["second"]);
    transport.close_cell("session", &cell1);
    assert!(binding1.cancellation.is_cancelled());
    assert!(!binding2.cancellation.is_cancelled());
    assert_eq!(*first.closed.lock().unwrap(), vec![cell1]);
    assert!(second.closed.lock().unwrap().is_empty());
    transport.remove_session("session");
    assert!(binding2.cancellation.is_cancelled());
    assert_eq!(*second.closed.lock().unwrap(), vec![cell2]);
}

#[tokio::test]
async fn preempt_yields_only_the_matching_observation_without_cancelling_the_cell() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let transport = Arc::new(PlatformTransport::new(Arc::new(RecordingCallback {
        messages: tx,
    })));
    let cell_id = CellId::new("cell-1".into());
    transport
        .register_cell(
            "session".into(),
            cell_id.clone(),
            Arc::new(NoopCodeModeSessionDelegate),
        )
        .unwrap();
    let binding = transport.delegate("session", &cell_id).unwrap();
    let pending = transport
        .begin_request(PlatformCommand::Wait {
            session_id: "session".into(),
            request: codex_code_mode_protocol::WaitRequest {
                cell_id: cell_id.clone(),
                yield_time_ms: 10_000,
                max_output_tokens: None,
            },
        })
        .unwrap();
    let request = next_message(&mut rx).await;
    let preempt = CancellationToken::new();
    let observer_transport = transport.clone();
    let observer_preempt = preempt.clone();
    let observation = tokio::spawn(async move {
        observer_transport
            .await_observation(
                pending,
                Duration::from_secs(2),
                "session".into(),
                cell_id,
                Some(observer_preempt),
            )
            .await
    });
    preempt.cancel();
    assert_eq!(
        next_message(&mut rx).await,
        serde_json::json!({
            "kind": "yield_observation", "session_id": "session", "cell_id": "cell-1", "request_id": request["request_id"],
        })
    );
    transport.accept_message(&serde_json::json!({
        "kind": "response", "request_id": request["request_id"], "response": {
            "kind": "wait", "outcome": { "LiveCell": { "Yielded": { "cell_id": "cell-1", "content_items": [], "code_mode_host_duration": null } } },
        },
    }).to_string()).unwrap();
    assert!(matches!(
        observation.await.unwrap().unwrap(),
        super::PlatformResponse::Wait { .. }
    ));
    assert!(!binding.cancellation.is_cancelled());
    assert!(
        transport
            .delegate("session", &CellId::new("cell-1".into()))
            .is_ok()
    );
    transport.fail_all("WebView exited".into());
    assert!(binding.cancellation.is_cancelled());
}

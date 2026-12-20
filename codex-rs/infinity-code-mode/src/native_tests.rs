use std::sync::Arc;

use codex_code_mode_protocol::CellId;
use codex_code_mode_protocol::CodeModeNestedToolCall;
use codex_code_mode_protocol::CodeModeOutputTruncation;
use codex_code_mode_protocol::CodeModeSession;
use codex_code_mode_protocol::CodeModeSessionCellExecutionLimits;
use codex_code_mode_protocol::CodeModeSessionDelegate;
use codex_code_mode_protocol::CodeModeSessionOptions;
use codex_code_mode_protocol::CodeModeSessionProvider;
use codex_code_mode_protocol::CodeModeToolKind;
use codex_code_mode_protocol::ExecuteRequest;
use codex_code_mode_protocol::NoopCodeModeSessionDelegate;
use codex_code_mode_protocol::NotificationFuture;
use codex_code_mode_protocol::ToolDefinition;
use codex_code_mode_protocol::ToolInvocationFuture;
use codex_code_mode_protocol::WaitRequest;
use serde_json::Value;
use tokio::sync::Notify;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::NativeCodeModeSessionProvider;

fn request(source: &str) -> ExecuteRequest {
    ExecuteRequest {
        tool_call_id: "test-call".to_string(),
        source: source.to_string(),
        enabled_tools: Vec::new(),
        yield_time_ms: Some(10_000),
        max_output_tokens: None,
    }
}

fn probe_request() -> ExecuteRequest {
    let mut command = request("text(await tools.probe({answer: 42}))");
    command.enabled_tools.push(ToolDefinition {
        name: "probe".to_string(),
        tool_name: serde_json::from_value(serde_json::json!({"namespace": null, "name": "probe"}))
            .expect("工具身份应符合上游协议"),
        description: "测试工具".to_string(),
        kind: CodeModeToolKind::Function,
        input_schema: None,
        input_schema_max_bytes: None,
        output_schema: None,
    });
    command
}

async fn execute(session: &Arc<dyn CodeModeSession>, source: &str) -> Value {
    let started = session
        .execute(request(source), Arc::new(NoopCodeModeSessionDelegate), None)
        .await
        .expect("应启动上游 cell");
    serde_json::to_value(started.initial_response().await.expect("应返回执行结果"))
        .expect("结果应可序列化")
}

#[tokio::test]
async fn native_factory_uses_upstream_session_storage_and_isolation() {
    let provider = NativeCodeModeSessionProvider::new().expect("应链接启用 Sandbox 的 V8");
    provider.availability().expect("后端应可用");
    let first = provider.create_session().await.expect("应创建会话");
    let second = provider.create_session().await.expect("应创建独立会话");
    assert_eq!(
        execute(&first, "store('answer', 42); text(load('answer'))").await["Result"]["content_items"]
            [0]["text"],
        "42"
    );
    assert_eq!(
        execute(&first, "text(load('answer') + 1)").await["Result"]["content_items"][0]["text"],
        "43"
    );
    assert_eq!(
        execute(&second, "text(load('answer'))").await["Result"]["content_items"][0]["text"],
        "undefined"
    );
    first.shutdown().await.expect("应关闭第一会话");
    second.shutdown().await.expect("应关闭第二会话");
}

#[tokio::test]
async fn native_factory_rejects_heap_limits_that_upstream_in_process_session_discards() {
    let provider = NativeCodeModeSessionProvider::new().expect("应链接启用 Sandbox 的 V8");
    let result = provider
        .create_session_with_limits(CodeModeSessionCellExecutionLimits {
            max_heap_size_bytes: Some(16 * 1024 * 1024),
            ..Default::default()
        })
        .await;
    assert!(matches!(result, Err(error) if error.contains("堆内存上限")));
    let session = provider
        .create_session_with_limits(CodeModeSessionCellExecutionLimits {
            max_yield_time_ms: Some(100),
            max_heap_size_bytes: None,
        })
        .await
        .expect("上游支持 yield 时间限制");
    session.shutdown().await.expect("应关闭会话");
}

#[tokio::test]
async fn native_factory_preserves_upstream_server_output_handling() {
    let provider = NativeCodeModeSessionProvider::new().expect("应链接启用 Sandbox 的 V8");
    let session = provider
        .create_session_with_options(CodeModeSessionOptions {
            output_truncation: CodeModeOutputTruncation::Server,
            ..Default::default()
        })
        .await
        .expect("应保留上游输出模式");
    assert_eq!(
        session.output_truncation(),
        CodeModeOutputTruncation::Server
    );
    assert_eq!(
        execute(&session, "text(42)").await["Result"]["content_items"][0]["text"],
        "42"
    );
    session.shutdown().await.expect("应关闭会话");
}

struct GatedDelegate {
    invoked: mpsc::UnboundedSender<Value>,
    closed: mpsc::UnboundedSender<CellId>,
    release: Notify,
}

impl CodeModeSessionDelegate for GatedDelegate {
    fn invoke_tool<'a>(
        &'a self,
        invocation: CodeModeNestedToolCall,
        cancellation: CancellationToken,
    ) -> ToolInvocationFuture<'a> {
        Box::pin(async move {
            self.invoked
                .send(invocation.input.expect("本测试工具应收到结构化参数"))
                .expect("接收端应存活");
            tokio::select! {
                () = self.release.notified() => Ok(serde_json::json!(43)),
                () = cancellation.cancelled() => Err("工具调用已取消".to_string()),
            }
        })
    }

    fn notify<'a>(
        &'a self,
        _call_id: String,
        _cell_id: CellId,
        _text: String,
        _cancellation: CancellationToken,
    ) -> NotificationFuture<'a> {
        Box::pin(async { Ok(()) })
    }

    fn cell_closed(&self, cell_id: &CellId) {
        self.closed.send(cell_id.clone()).expect("接收端应存活");
    }
}

#[tokio::test]
async fn native_session_keeps_nested_tool_alive_across_preemption_and_wait() {
    let provider = NativeCodeModeSessionProvider::new().expect("应链接启用 Sandbox 的 V8");
    let session = provider.create_session().await.expect("应创建会话");
    let (invoked_tx, mut invoked_rx) = mpsc::unbounded_channel();
    let (closed_tx, mut closed_rx) = mpsc::unbounded_channel();
    let delegate = Arc::new(GatedDelegate {
        invoked: invoked_tx,
        closed: closed_tx,
        release: Notify::new(),
    });
    let preempt = CancellationToken::new();
    let started = session
        .execute(probe_request(), delegate.clone(), Some(preempt.clone()))
        .await
        .expect("应启动 cell");
    let cell_id = started.cell_id.clone();
    let observation = tokio::spawn(started.initial_response());
    assert_eq!(
        invoked_rx.recv().await,
        Some(serde_json::json!({"answer": 42}))
    );
    preempt.cancel();
    let yielded = observation
        .await
        .expect("观察任务应完成")
        .expect("应让出观察");
    assert!(
        serde_json::to_value(yielded)
            .unwrap()
            .get("Yielded")
            .is_some()
    );
    delegate.release.notify_one();
    let result = session
        .wait(
            WaitRequest {
                cell_id: cell_id.clone(),
                yield_time_ms: 10_000,
                max_output_tokens: None,
            },
            None,
        )
        .await
        .expect("应继续观察同一 cell");
    let value = serde_json::to_value(result).expect("结果应可序列化");
    assert_eq!(
        value["LiveCell"]["Result"]["content_items"][0]["text"],
        "43"
    );
    assert_eq!(closed_rx.recv().await, Some(cell_id));
    session.shutdown().await.expect("应关闭会话");
}

#[tokio::test]
async fn native_termination_completes_pending_observation_and_releases_delegate() {
    let provider = NativeCodeModeSessionProvider::new().expect("应链接启用 Sandbox 的 V8");
    let session = provider.create_session().await.expect("应创建会话");
    let (invoked_tx, mut invoked_rx) = mpsc::unbounded_channel();
    let (closed_tx, mut closed_rx) = mpsc::unbounded_channel();
    let delegate = Arc::new(GatedDelegate {
        invoked: invoked_tx,
        closed: closed_tx,
        release: Notify::new(),
    });
    let started = session
        .execute(probe_request(), delegate, None)
        .await
        .expect("应启动 cell");
    let cell_id = started.cell_id.clone();
    let observation = tokio::spawn(started.initial_response());
    assert_eq!(
        invoked_rx.recv().await,
        Some(serde_json::json!({"answer": 42}))
    );
    let terminated = session
        .terminate(cell_id.clone().into())
        .await
        .expect("应终止 cell");
    assert!(
        serde_json::to_value(terminated).unwrap()["LiveCell"]
            .get("Terminated")
            .is_some()
    );
    let final_observation = observation
        .await
        .expect("观察任务应完成")
        .expect("观察应有终态");
    assert!(
        serde_json::to_value(final_observation)
            .unwrap()
            .get("Terminated")
            .is_some()
    );
    assert_eq!(closed_rx.recv().await, Some(cell_id));
    assert_eq!(
        execute(&session, "text(42)").await["Result"]["content_items"][0]["text"],
        "42"
    );
    session.shutdown().await.expect("应关闭会话");
}

#[tokio::test]
async fn native_session_reports_script_errors_and_remains_usable() {
    let provider = NativeCodeModeSessionProvider::new().expect("应链接启用 Sandbox 的 V8");
    let session = provider.create_session().await.expect("应创建会话");
    let failed = execute(&session, "throw new Error('expected-script-error')").await;
    assert!(
        failed["Result"]["error_text"]
            .as_str()
            .unwrap()
            .contains("expected-script-error")
    );
    assert_eq!(
        execute(&session, "text(42)").await["Result"]["content_items"][0]["text"],
        "42"
    );
    session.shutdown().await.expect("应关闭会话");
}

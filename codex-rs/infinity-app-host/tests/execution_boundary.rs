//! 自有执行能力经 core 接入后的公开事件回归，不向上游测试套件插入产品用例。

// 测试服务端的协议断言失败必须直接使测试失败，不转成可恢复的业务错误。
#![allow(clippy::expect_used)]

use anyhow::Result;
use codex_config::types::ApprovalsReviewer;
use codex_core::TurnInputRequest;
use codex_core::config::Constrained;
use codex_exec_server::ProcessFileSystemIsolation;
use codex_exec_server::REMOTE_ENVIRONMENT_ID;
use codex_protocol::config_types::CollaborationMode;
use codex_protocol::config_types::ModeKind;
use codex_protocol::config_types::Settings;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::EnvironmentConfigState;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::SandboxPolicy;
use codex_protocol::protocol::ThreadSettingsOverrides;
use codex_protocol::protocol::TurnEnvironmentSelection;
use codex_protocol::user_input::UserInput;
use codex_utils_path_uri::PathUri;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_function_call;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::mount_sse_sequence;
use core_test_support::responses::sse;
use core_test_support::responses::start_mock_server;
use core_test_support::test_codex::TestCodex;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event_with_timeout;
use futures_util::SinkExt;
use futures_util::StreamExt;
use serde_json::Value;
use serde_json::json;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exec_command_emits_failed_item_when_remote_process_does_not_start() -> Result<()> {
    verify_failed_process_events(ProcessFileSystemIsolation::PerCommand).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_boundary_omits_process_sandbox_and_preserves_failed_events() -> Result<()> {
    verify_failed_process_events(ProcessFileSystemIsolation::ExternalBoundary).await
}

async fn read_exec_server_json(websocket: &mut WebSocketStream<TcpStream>) -> Value {
    read_exec_server_json_with_timeout(websocket, Duration::from_secs(5)).await
}

async fn read_exec_server_json_with_timeout(
    websocket: &mut WebSocketStream<TcpStream>,
    wait: Duration,
) -> Value {
    loop {
        match timeout(wait, websocket.next())
            .await
            .expect("websocket read should not time out")
            .expect("websocket should stay open")
            .expect("websocket frame should read")
        {
            Message::Text(text) => {
                return serde_json::from_str(text.as_ref()).expect("valid JSON-RPC message");
            }
            Message::Binary(bytes) => {
                return serde_json::from_slice(bytes.as_ref()).expect("valid JSON-RPC message");
            }
            Message::Ping(_) | Message::Pong(_) => {}
            other => panic!("expected JSON-RPC message, got {other:?}"),
        }
    }
}

async fn accept_initialized_exec_server(listener: TcpListener) -> WebSocketStream<TcpStream> {
    let (stream, _) = listener.accept().await.expect("connection");
    let mut websocket = accept_async(stream).await.expect("websocket handshake");

    let initialize = read_exec_server_json(&mut websocket).await;
    assert_eq!(initialize["method"], "initialize");
    websocket
        .send(Message::Text(
            json!({
                "id": initialize["id"],
                "result": { "sessionId": "test-session" }
            })
            .to_string()
            .into(),
        ))
        .await
        .expect("initialize response");
    let initialized = read_exec_server_json(&mut websocket).await;
    assert_eq!(initialized["method"], "initialized");

    websocket
}

async fn send_environment_info(
    websocket: &mut WebSocketStream<TcpStream>,
    isolation: ProcessFileSystemIsolation,
) {
    let info = read_exec_server_json(websocket).await;
    assert_eq!(info["method"], "environment/info");
    websocket
        .send(Message::Text(
            json!({
                "id": info["id"],
                "result": { "shell": { "name": "zsh", "path": "/bin/zsh" }, "capabilities": { "processFilesystemIsolation": isolation } }
            })
            .to_string()
            .into(),
        ))
        .await
        .expect("environment info response");
}

async fn serve_environment_rejecting_process_start(
    listener: TcpListener,
    message: &str,
    isolation: ProcessFileSystemIsolation,
) {
    let mut websocket = accept_initialized_exec_server(listener).await;
    send_environment_info(&mut websocket, isolation).await;

    loop {
        let request =
            read_exec_server_json_with_timeout(&mut websocket, Duration::from_secs(30)).await;
        if request["method"] == "process/start" {
            match isolation {
                ProcessFileSystemIsolation::PerCommand => {
                    assert!(!request["params"]["sandbox"].is_null())
                }
                ProcessFileSystemIsolation::ExternalBoundary => {
                    assert_eq!(request["params"]["sandbox"], Value::Null)
                }
            }
        }
        let response = match request["method"].as_str() {
            Some("process/start") => json!({
                "id": request["id"],
                "error": { "code": -32000, "message": message }
            }),
            Some("fs/canonicalize") => json!({
                "id": request["id"],
                "result": { "path": request["params"]["path"] }
            }),
            Some("fs/getMetadata") => json!({
                "id": request["id"],
                "error": { "code": -32004, "message": "not found" }
            }),
            Some("fs/walk") => json!({
                "id": request["id"],
                "result": { "entries": [], "errors": [], "truncated": false }
            }),
            method => panic!("unexpected exec-server request: {method:?}"),
        };
        websocket
            .send(Message::Text(response.to_string().into()))
            .await
            .expect("exec-server response");
        if request["method"] == "process/start" {
            return;
        }
    }
}
async fn verify_failed_process_events(isolation: ProcessFileSystemIsolation) -> Result<()> {
    const CALL_ID: &str = "remote-process-start-failure";
    const FAILURE_MESSAGE: &str = "simulated process/start failure";

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let exec_server_url = format!("ws://{}", listener.local_addr()?);
    let exec_server = tokio::spawn(serve_environment_rejecting_process_start(
        listener,
        FAILURE_MESSAGE,
        isolation,
    ));
    let server = start_mock_server().await;
    let response_mock = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_response_created("resp-1"),
                ev_function_call(
                    CALL_ID,
                    "exec_command",
                    &json!({
                        "cmd": "echo unreachable",
                        "environment_id": REMOTE_ENVIRONMENT_ID,
                        "login": false,
                        "yield_time_ms": 1_000,
                    })
                    .to_string(),
                ),
                ev_completed("resp-1"),
            ]),
            sse(vec![
                ev_response_created("resp-2"),
                ev_assistant_message("msg-2", "done"),
                ev_completed("resp-2"),
            ]),
        ],
    )
    .await;
    let mut builder = test_codex()
        .with_exec_server_url(exec_server_url)
        .with_config(|config| {
            config.project_doc_max_bytes = 0;
            config.permissions.approval_policy = Constrained::allow_any(AskForApproval::Never);
        });
    let test = builder.build_with_remote_and_local_env(&server).await?;
    let remote_selection = TurnEnvironmentSelection {
        environment_id: REMOTE_ENVIRONMENT_ID.to_string(),
        cwd: PathUri::from_abs_path(&test.config.cwd),
        workspace_roots: vec![PathUri::from_abs_path(&test.config.cwd)],
        selected_capability_roots: Default::default(),
        config: EnvironmentConfigState::FromThread,
    };
    submit_turn_with_approval_and_environments(
        &test,
        "run the remote command",
        vec![remote_selection],
        AskForApproval::Never,
    )
    .await?;

    let started_event = wait_for_event_with_timeout(
        &test.codex,
        |event| {
            matches!(
                event,
                EventMsg::ItemStarted(started)
                    if matches!(
                        &started.item,
                        codex_protocol::items::TurnItem::CommandExecution(item)
                            if item.id == CALL_ID
                    )
            )
        },
        Duration::from_secs(30),
    )
    .await;
    let EventMsg::ItemStarted(started) = started_event else {
        unreachable!("event predicate only accepts ItemStarted");
    };
    let codex_protocol::items::TurnItem::CommandExecution(started_item) = started.item else {
        unreachable!("event predicate only accepts CommandExecution");
    };

    let event = wait_for_event_with_timeout(
        &test.codex,
        |event| {
            matches!(
                event,
                EventMsg::ItemCompleted(completed)
                    if matches!(
                        &completed.item,
                        codex_protocol::items::TurnItem::CommandExecution(item)
                            if item.id == CALL_ID
                    )
            )
        },
        Duration::from_secs(30),
    )
    .await;
    let EventMsg::ItemCompleted(completed) = event else {
        unreachable!("event predicate only accepts ItemCompleted");
    };
    let codex_protocol::items::TurnItem::CommandExecution(item) = completed.item else {
        unreachable!("event predicate only accepts CommandExecution");
    };
    assert_eq!(
        item.status,
        codex_protocol::items::CommandExecutionStatus::Failed
    );
    assert_eq!(item.exit_code, Some(-1));
    assert_eq!(item.command, started_item.command);
    assert_eq!(item.cwd, started_item.cwd);
    assert_eq!(item.process_id, started_item.process_id);
    assert!(
        item.aggregated_output
            .as_deref()
            .is_some_and(|output| output.contains(FAILURE_MESSAGE)),
        "unexpected command output: {:?}",
        item.aggregated_output,
    );
    // 启动失败没有可续写的进程；只保留上游的一对生命周期事件，不能再由宿主补发。
    assert_eq!(item.process_id, None);
    let mut started_count = 1;
    let mut completed_count = 1;
    loop {
        let event = wait_for_event_with_timeout(
            &test.codex,
            |event| {
                matches!(
                    event,
                    EventMsg::ItemStarted(_)
                        | EventMsg::ItemCompleted(_)
                        | EventMsg::TurnComplete(_)
                )
            },
            Duration::from_secs(30),
        )
        .await;
        match event {
            EventMsg::ItemStarted(started) if matches!(&started.item, codex_protocol::items::TurnItem::CommandExecution(item) if item.id == CALL_ID) => {
                started_count += 1
            }
            EventMsg::ItemCompleted(completed) if matches!(&completed.item, codex_protocol::items::TurnItem::CommandExecution(item) if item.id == CALL_ID) => {
                completed_count += 1
            }
            EventMsg::TurnComplete(_) => break,
            _ => {}
        }
    }
    assert_eq!(started_count, 1);
    assert_eq!(completed_count, 1);
    assert!(
        response_mock
            .function_call_output_text(CALL_ID)
            .is_some_and(|output| output.contains(FAILURE_MESSAGE))
    );
    exec_server.await?;

    Ok(())
}
async fn submit_turn_with_approval_and_environments(
    test: &TestCodex,
    prompt: &str,
    environments: Vec<TurnEnvironmentSelection>,
    approval_policy: AskForApproval,
) -> Result<()> {
    let turn_environment_selections = codex_protocol::protocol::TurnEnvironmentSelections::new(
        test.config.cwd.clone(),
        environments,
    );
    test.codex
        .start_or_steer_turn(
            TurnInputRequest::user_input(vec![UserInput::Text {
                text: prompt.into(),
                text_elements: Vec::new(),
            }])
            .with_thread_settings(ThreadSettingsOverrides {
                environments: Some(turn_environment_selections.into_requests()),
                approval_policy: Some(approval_policy),
                approvals_reviewer: Some(ApprovalsReviewer::User),
                sandbox_policy: Some(SandboxPolicy::new_read_only_policy()),
                collaboration_mode: Some(CollaborationMode {
                    mode: ModeKind::Default,
                    settings: Settings {
                        model: test.session_configured.model.clone(),
                        reasoning_effort: None,
                        developer_instructions: None,
                    },
                }),
                ..Default::default()
            }),
        )
        .await?;

    Ok(())
}

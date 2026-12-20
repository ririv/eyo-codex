use super::LocalProcessSpawnExtension;
use codex_extension_api::ExtensionRegistryBuilder;

use anyhow::Result;
use codex_core::TurnInputRequest;
use codex_protocol::ThreadId;
use codex_protocol::items::CommandExecutionStatus;
use codex_protocol::items::TurnItem;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::SandboxPolicy;
use codex_protocol::protocol::ThreadSettingsOverrides;
use codex_protocol::user_input::UserInput;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_function_call;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::mount_sse_sequence;
use core_test_support::responses::sse;
use core_test_support::responses::start_mock_server;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event_with_timeout;
use infinity_exec_hooks::local::LocalProcessInheritedFile;
use infinity_exec_hooks::local::LocalProcessSpawnProvider;
use serde_json::json;
use std::fs::File;
use std::io::Read;
use std::io::Seek;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

#[derive(Debug)]
struct RecordingSpawnProvider {
    writer: File,
    threads: Mutex<Vec<ThreadId>>,
}

impl LocalProcessSpawnProvider for RecordingSpawnProvider {
    fn prepare(&self, thread_id: ThreadId) -> Result<Vec<LocalProcessInheritedFile>, String> {
        self.threads
            .lock()
            .map_err(|error| error.to_string())?
            .push(thread_id);
        Ok(vec![LocalProcessInheritedFile::new(
            "CODEX_TEST_INHERITED_FD",
            self.writer.try_clone().map_err(|error| error.to_string())?,
        )])
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_commands_inherit_fresh_attachments_for_their_thread() -> Result<()> {
    let server = start_mock_server().await;
    let commands = [false, true]
        .into_iter()
        .enumerate()
        .map(|(index, tty)| {
            let response_id = format!("resp-{index}");
            sse(vec![
                ev_response_created(&response_id),
                ev_function_call(
                    &format!("local-fd-{index}"),
                    "exec_command",
                    &json!({
                        "cmd": "printf provider-ok >&\"$CODEX_TEST_INHERITED_FD\"",
                        "login": false,
                        "tty": tty,
                        "yield_time_ms": 1000,
                    })
                    .to_string(),
                ),
                ev_completed(&response_id),
            ])
        })
        .chain(std::iter::once(sse(vec![
            ev_response_created("done"),
            ev_assistant_message("msg-done", "done"),
            ev_completed("done"),
        ])))
        .collect();
    let response_mock = mount_sse_sequence(&server, commands).await;
    // Rust 创建和克隆的 File 带 CLOEXEC；实际执行必须经 Attached 显式继承。
    let writer = tempfile::tempfile()?;
    let mut reader = writer.try_clone()?;
    let provider = Arc::new(RecordingSpawnProvider {
        writer,
        threads: Mutex::new(Vec::new()),
    });
    let configured_provider = Arc::clone(&provider);
    let mut extensions = ExtensionRegistryBuilder::new();
    extensions.thread_lifecycle_contributor(Arc::new(LocalProcessSpawnExtension::new(
        configured_provider,
    )));
    let test = test_codex()
        .with_extensions(Arc::new(extensions.build()))
        .build(&server)
        .await?;
    test.submit_turn("run both commands").await?;

    reader.rewind()?;
    let mut written = String::new();
    reader.read_to_string(&mut written)?;
    assert_eq!(written, "provider-okprovider-ok");
    let threads = provider.threads.lock().expect("记录线程");
    assert_eq!(
        threads.as_slice(),
        &[
            test.session_configured.thread_id,
            test.session_configured.thread_id
        ]
    );
    for call in ["local-fd-0", "local-fd-1"] {
        let output = response_mock
            .function_call_output_text(call)
            .expect("命令结果");
        assert!(output.contains("Process exited with code 0"), "{output}");
    }
    Ok(())
}

#[derive(Debug)]
struct RejectedSpawnProvider;

impl LocalProcessSpawnProvider for RejectedSpawnProvider {
    fn prepare(&self, _thread_id: ThreadId) -> Result<Vec<LocalProcessInheritedFile>, String> {
        Err("test attachment unavailable".to_string())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_attachment_failure_uses_one_upstream_lifecycle_pair() -> Result<()> {
    let server = start_mock_server().await;
    let response_mock = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_response_created("launch"),
                ev_function_call(
                    "local-failure",
                    "exec_command",
                    &json!({
                        "cmd": "echo unreachable", "login": false,
                    })
                    .to_string(),
                ),
                ev_completed("launch"),
            ]),
            sse(vec![
                ev_response_created("done"),
                ev_assistant_message("msg-done", "done"),
                ev_completed("done"),
            ]),
        ],
    )
    .await;
    let mut extensions = ExtensionRegistryBuilder::new();
    extensions.thread_lifecycle_contributor(Arc::new(LocalProcessSpawnExtension::new(Arc::new(
        RejectedSpawnProvider,
    ))));
    let test = test_codex()
        .with_extensions(Arc::new(extensions.build()))
        .build(&server)
        .await?;
    test.codex
        .start_or_steer_turn(
            TurnInputRequest::user_input(vec![UserInput::Text {
                text: "run the command".to_string(),
                text_elements: Vec::new(),
            }])
            .with_thread_settings(ThreadSettingsOverrides {
                approval_policy: Some(AskForApproval::Never),
                sandbox_policy: Some(SandboxPolicy::DangerFullAccess),
                ..Default::default()
            }),
        )
        .await?;
    let mut started = Vec::new();
    let mut completed = Vec::new();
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
            EventMsg::ItemStarted(event) => {
                if let TurnItem::CommandExecution(item) = event.item {
                    started.push(item);
                }
            }
            EventMsg::ItemCompleted(event) => {
                if let TurnItem::CommandExecution(item) = event.item {
                    completed.push(item);
                }
            }
            EventMsg::TurnComplete(_) => break,
            _ => {}
        }
    }
    assert_eq!(started.len(), 1);
    assert_eq!(completed.len(), 1);
    assert_eq!(started[0].id, "local-failure");
    assert_eq!(completed[0].id, started[0].id);
    assert_eq!(completed[0].command, started[0].command);
    assert_eq!(started[0].process_id, None);
    assert_eq!(completed[0].process_id, None);
    assert_eq!(completed[0].status, CommandExecutionStatus::Failed);
    assert!(
        completed[0]
            .aggregated_output
            .as_deref()
            .is_some_and(|output| output.contains("test attachment unavailable"))
    );
    assert!(
        response_mock
            .function_call_output_text("local-failure")
            .is_some_and(|output| output.contains("test attachment unavailable"))
    );
    Ok(())
}

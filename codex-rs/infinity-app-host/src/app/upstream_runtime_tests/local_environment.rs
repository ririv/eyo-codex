use super::*;
use codex_protocol::openai_models::{ApplyPatchToolType, ConfigShellToolType};

#[test]
fn local_chat_and_http_mcp_work_without_local_processes() -> anyhow::Result<()> {
    run_host_test(check_process_free_local_environment())
}

async fn check_process_free_local_environment() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let home = root.path().join(".codex");
    std::fs::create_dir_all(&home)?;
    let server = start_mock_server().await;
    super::mcp_reload::mount_mcp(&server).await;
    let model_requests = mount_sse_sequence(
        &server,
        vec![sse(vec![
            ev_response_created("local-round"),
            ev_assistant_message("local-message", "你好"),
            ev_completed("local-round"),
        ])],
    )
    .await;
    let mut model = codex_models_manager::model_info::model_info_from_slug("gpt-5.1");
    model.shell_type = ConfigShellToolType::UnifiedExec;
    model.apply_patch_tool_type = Some(ApplyPatchToolType::Freeform);
    let catalog = write_test_catalog(&home, model)?;
    let uri = server.uri();
    std::fs::write(
        home.join("config.toml"),
        format!(
            r#"
model = "gpt-5.1"
model_provider = "test_provider"
model_catalog_json = {catalog:?}
[model_providers.test_provider]
name = "Test"
base_url = "{uri}/v1"
wire_api = "responses"
[features]
shell_tool = true
unified_exec = true
[mcp_servers.docs]
url = "{uri}/mcp"
required = true
[mcp_servers.local_command]
command = "/usr/bin/touch"
args = [{stdio_marker:?}]
"#,
            catalog = catalog.to_string_lossy(),
            stdio_marker = root.path().join("stdio-started").to_string_lossy(),
        ),
    )?;
    let (_, ctx, mut rx) =
        start_test_host_with_local_execution(home, LocalProcessExecution::Disabled).await?;
    let init = rpc(
        &ctx.jsonrpc_state,
        0,
        1,
        "initialize",
        json!({"clientInfo":{"name":"infinity_test","version":"1"},"capabilities":{"experimentalApi":true}}),
    )
    .await;
    assert!(init.get("result").is_some(), "{init}");

    let prepared = host_rpc(
        &ctx,
        2,
        "ext/executionEnvironment/prepare",
        json!({"type":"localStandalone"}),
    )
    .await?;
    assert_eq!(prepared["result"]["environmentId"], "local", "{prepared}");
    let cwd = prepared["result"]["cwd"]
        .as_str()
        .with_context(|| format!("{prepared}"))?;
    let path = std::path::Path::new(cwd);
    assert_eq!(
        path.parent(),
        Some(root.path().join("chat-workspaces").as_path())
    );
    let fixture = path.join("fixture.txt");
    let contents = base64::engine::general_purpose::STANDARD.encode("文件接口不依赖 shell");
    let written = host_rpc(
        &ctx,
        30,
        "fs/writeFile",
        json!({"path":fixture,"dataBase64":contents}),
    )
    .await?;
    assert!(written.get("result").is_some(), "{written}");
    let read = host_rpc(&ctx, 31, "fs/readFile", json!({"path":fixture})).await?;
    assert_eq!(read["result"]["dataBase64"], contents, "{read}");
    let listing = host_rpc(&ctx, 3, "ext/fs/readDirectory", json!({"path":cwd})).await?;
    assert_eq!(
        listing["result"]["entries"][0]["fileName"], "fixture.txt",
        "{listing}"
    );

    let start = host_rpc(
        &ctx,
        4,
        "thread/start",
        json!({"cwd":cwd,"environments":[{"environmentId":"local","cwd":cwd,"runtimeWorkspaceRoots":[cwd]}]}),
    )
    .await?;
    let id = start["result"]["thread"]["id"]
        .as_str()
        .with_context(|| format!("{start}"))?;
    let thread_id = ThreadId::from_string(id)?;
    assert_eq!(
        super::mcp_reload::mcp_session(&ctx, thread_id).await?,
        "mcp-1",
    );
    let turn = host_rpc(
        &ctx,
        5,
        "turn/start",
        json!({"threadId":id,"input":[{"type":"text","text":"你好"}]}),
    )
    .await?;
    assert!(turn.get("result").is_some(), "{turn}");
    let completed = event(&mut rx, "turn/completed").await;
    assert_eq!(completed["params"]["turn"]["status"], "completed");
    let requests = model_requests.requests();
    let tools = requests[0].body_json()["tools"].to_string();
    assert!(tools.contains("\"apply_patch\""), "{tools}");
    assert!(!tools.contains("\"exec_command\""), "{tools}");
    assert!(!tools.contains("\"write_stdin\""), "{tools}");
    let thread = ctx.thread_manager.get_thread(thread_id).await?;
    let (mcp_config, _) = thread.current_mcp_config_and_runtime_context().await;
    timeout(Duration::from_secs(5), async {
        let mut interval = tokio::time::interval(Duration::from_millis(25));
        loop {
            interval.tick().await;
            let statuses = thread.mcp_connection_statuses(&mcp_config).await;
            if statuses.iter().any(|(server, status)| {
                server.name() == "local_command"
                    && *status == codex_protocol::mcp::McpServerConnectionStatus::Failed
            }) {
                break;
            }
        }
    })
    .await
    .context("本机 stdio MCP 应以不支持进程结束启动")?;
    assert!(
        !root.path().join("stdio-started").exists(),
        "本机 stdio MCP 不应尝试启动"
    );

    let command = host_rpc(
        &ctx,
        6,
        "command/exec",
        json!({"command":["/usr/bin/true"]}),
    )
    .await?;
    assert_eq!(
        command["error"]["message"], "the local environment does not support starting processes",
        "{command}"
    );
    Ok(())
}

use super::*;
use codex_app_server::host_hooks::ThreadReloadMcpPolicy;
use codex_app_server_protocol::ThreadResumeParams;
use std::sync::atomic::{AtomicUsize, Ordering};
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

pub(super) async fn mount_mcp(server: &MockServer) {
    let sessions = AtomicUsize::new(0);
    let endpoint = "^/mcp(-moved)?$";
    Mock::given(method("GET"))
        .and(path_regex(endpoint))
        .respond_with(ResponseTemplate::new(405))
        .mount(server)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex(endpoint))
        .respond_with(ResponseTemplate::new(204))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(endpoint))
        .respond_with(move |request: &Request| {
            let body: Value = request.body_json().unwrap();
            if body.get("id").is_none() {
                return ResponseTemplate::new(202);
            }
            let mut response = ResponseTemplate::new(200);
            let result = match body["method"].as_str().unwrap() {
                "initialize" => {
                    let session = sessions.fetch_add(1, Ordering::Relaxed) + 1;
                    response = response.insert_header("mcp-session-id", format!("mcp-{session}"));
                    json!({"protocolVersion":body["params"]["protocolVersion"],"capabilities":{"tools":{}},"serverInfo":{"name":"docs","version":"1"}})
                }
                "tools/list" => json!({"tools":[{"name":"session","inputSchema":{"type":"object"}}]}),
                "tools/call" => {
                    let session = request.headers["mcp-session-id"].to_str().unwrap();
                    json!({"content":[{"type":"text","text":session}]})
                }
                other => panic!("测试 MCP 收到未预期的方法：{other}"),
            };
            response.set_body_json(json!({"jsonrpc":"2.0","id":body["id"],"result":result}))
        })
        .mount(server)
        .await;
}

pub(super) async fn mcp_session(ctx: &JsonRpcContext, id: ThreadId) -> anyhow::Result<String> {
    let thread = ctx.thread_manager.get_thread(id).await?;
    let result = timeout(
        Duration::from_secs(5),
        thread.call_mcp_tool("docs", None, "session", Some(json!({})), None),
    )
    .await??;
    Ok(result.content[0]["text"]
        .as_str()
        .context("MCP 工具未返回连接标识")?
        .to_owned())
}

#[test]
fn provider_reload_hands_off_unchanged_http_mcp_and_reconnects_changed_mcp() -> anyhow::Result<()> {
    run_host_test(check_mcp_handoff())
}

async fn check_mcp_handoff() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let home = root.path().join(".codex");
    std::fs::create_dir_all(&home)?;
    let server = start_mock_server().await;
    mount_mcp(&server).await;
    mount_sse_sequence(
        &server,
        vec![sse(vec![
            ev_response_created("mcp-round"),
            ev_assistant_message("mcp-message", "ok"),
            ev_completed("mcp-round"),
        ])],
    )
    .await;
    let catalog = write_test_catalog(
        &home,
        codex_models_manager::model_info::model_info_from_slug("gpt-5.1"),
    )?;
    let uri = server.uri();
    std::fs::write(
        home.join("config.toml"),
        format!(
            r#"
model = "gpt-5.1"
model_provider = "first_provider"
model_catalog_json = {catalog:?}
[model_providers.first_provider]
name = "First"
base_url = "{uri}/v1"
wire_api = "responses"
[model_providers.second_provider]
name = "Second"
base_url = "{uri}/v1"
wire_api = "responses"
[mcp_servers.docs]
url = "{uri}/mcp"
required = true
"#,
            catalog = catalog.to_string_lossy()
        ),
    )?;
    let (_, ctx, mut rx) = start_test_host(home).await?;
    let state = &ctx.jsonrpc_state;
    let init = rpc(
        state,
        0,
        1,
        "initialize",
        json!({"clientInfo":{"name":"infinity_test","version":"1"}}),
    )
    .await;
    assert!(init.get("result").is_some(), "{init}");
    let start = host_rpc(
        &ctx,
        2,
        "thread/start",
        json!({"model":"gpt-5.1","modelProvider":"first_provider"}),
    )
    .await?;
    let id = start["result"]["thread"]["id"]
        .as_str()
        .with_context(|| format!("{start}"))?;
    let thread_id = ThreadId::from_string(id)?;
    let original = mcp_session(&ctx, thread_id).await?;
    let turn = host_rpc(
        &ctx,
        3,
        "turn/start",
        json!({"threadId":id,"input":[{"type":"text","text":"建立历史"}]}),
    )
    .await?;
    assert!(turn.get("result").is_some(), "{turn}");
    event(&mut rx, "turn/completed").await;
    let requested = host_rpc(&ctx, 4, "ext/thread/selectModel", json!({
        "threadId":id,"model":"gpt-5.1","modelProvider":"second_provider","serviceTier":"default","reasoningEffort":null
    })).await?;
    assert!(requested.get("result").is_some(), "{requested}");
    let mut switched = requested;
    timeout(Duration::from_secs(15), async {
        while switched.get("error").is_some()
            || matches!(
                switched["result"]["next"]["type"].as_str(),
                Some("pending" | "applying")
            )
        {
            event(&mut rx, "ext/thread/modelSelection/changed").await;
            switched = host_rpc(&ctx, 5, "ext/thread/modelContext", json!({"threadId":id})).await?;
        }
        anyhow::Ok(())
    })
    .await??;
    assert_eq!(
        switched["result"]["modelProvider"], "second_provider",
        "{switched}"
    );
    assert_eq!(mcp_session(&ctx, thread_id).await?, original);
    assert!(
        !server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .any(|request| request.method == "DELETE"
                && request
                    .headers
                    .get("mcp-session-id")
                    .is_some_and(|value| value == original.as_str()))
    );

    // 只改 MCP 地址：必须建立新连接，不能把原会话标识发给新地址。
    let changed = state
        .upstream
        .reload_for_host(
            0,
            ThreadResumeParams {
                thread_id: id.to_owned(),
                model_provider: Some("first_provider".to_owned()),
                config: Some(std::collections::HashMap::from([(
                    "mcp_servers.docs.url".to_owned(),
                    json!(format!("{uri}/mcp-moved")),
                )])),
                exclude_turns: true,
                ..ThreadResumeParams::default()
            },
            ThreadReloadMcpPolicy::PreserveUnchanged,
        )
        .await;
    assert!(
        matches!(changed, JSONRPCMessage::Response(_)),
        "{changed:?}"
    );
    assert_ne!(mcp_session(&ctx, thread_id).await?, original);
    assert!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .any(|request| request.url.path() == "/mcp-moved"
                && request
                    .body_json::<Value>()
                    .is_ok_and(|body| body["method"] == "initialize"))
    );
    ctx.thread_manager
        .get_thread(thread_id)
        .await?
        .shutdown_and_wait()
        .await?;
    Ok(())
}

use super::*;
use crate::transport::jsonrpc_v2::handle_jsonrpc_to_payload;

#[test]
fn web_tools_are_available_to_existing_threads_without_thread_registration() -> anyhow::Result<()> {
    run_host_test(check_web_tools_for_existing_threads())
}

async fn check_web_tools_for_existing_threads() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let home = root.path().join(".codex");
    std::fs::create_dir(&home)?;
    let server = start_mock_server().await;
    std::fs::write(
        home.join("config.toml"),
        format!(
            "model = \"gpt-5.1\"\nmodel_provider = \"web_tool_test\"\n\
        [model_providers.web_tool_test]\nname = \"Web Tool Test\"\nbase_url = \"{}/v1\"\n\
        wire_api = \"responses\"\nrequires_openai_auth = false\n",
            server.uri(),
        ),
    )?;
    let parts = timeout(
        Duration::from_secs(30),
        build_global_state_parts(home.clone(), None, None, None, LocalProcessExecution::Enabled),
    )
    .await??;
    let state = parts.jsonrpc_state.clone();
    let ctx = JsonRpcContext {
        rt_handle: tokio::runtime::Handle::current(),
        config: parts.config,
        state_db: parts.state_db,
        thread_store: parts.thread_store,
        thread_manager: parts.thread_manager,
        auth_manager: parts.auth_manager,
        env_vars: Arc::new(Mutex::new(parts.env_vars)),
        instances: parts.instances,
        codex_home: home,
        jsonrpc_state: state.clone(),
    };
    let (events, mut received) = mpsc::unbounded_channel();
    state
        .hub()
        .set_listener_for_connection(0, Arc::new(Events(events)));
    let attached = host_rpc(
        &ctx,
        1,
        "ext/client/attach",
        json!({
            "clientInfo":{"name":"app-ui","version":"0.0.1", "title":"Eyo"},
            "capabilities":{"experimentalApi":true}
        }),
    )
    .await?;
    assert!(attached.get("result").is_some(), "{attached}");
    let opened = host_rpc(&ctx, 2, "thread/start", json!({"historyMode":"paginated"})).await?;
    let thread_id = opened["result"]["thread"]["id"]
        .as_str()
        .expect("应创建会话");
    let registered = host_rpc(&ctx, 3, "ext/appUiTools/register", json!({
        "tools": [{
            "type":"namespace", "name":"app_ui", "description":"Web UI tools",
            "tools":[{
                "type":"function", "name":"get_client_info", "description":"Read the active Web client",
                "inputSchema":{"type":"object","properties":{},"additionalProperties":false},
                "deferLoading":false
            }]
        }]
    })).await?;
    assert!(registered.get("result").is_some(), "{registered}");

    let model = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_response_created("web-1"),
                ev_function_call_with_namespace("web-tool-call", "app_ui", "get_client_info", "{}"),
                ev_completed("web-1"),
            ]),
            sse(vec![
                ev_response_created("web-2"),
                ev_assistant_message("web-result", "已读取页面信息。"),
                ev_completed("web-2"),
            ]),
        ],
    )
    .await;
    let started = host_rpc(
        &ctx,
        4,
        "turn/start",
        json!({
            "threadId":thread_id,"input":[{"type":"text","text":"当前是什么页面？"}]
        }),
    )
    .await?;
    let turn_id = started["result"]["turn"]["id"]
        .as_str()
        .expect("应开始轮次");
    timeout(Duration::from_secs(20), async {
        let mut saw_tool = false;
        let mut timeline = Vec::new();
        loop {
            let event = received.recv().await.expect("应收到会话事件");
            assert_ne!(event["method"], "item/tool/call");
            if event["method"] == "ext/appUiTools/call" {
                assert!(!saw_tool);
                saw_tool = true;
                assert_eq!(event["params"], json!({
                    "threadId":thread_id, "turnId":turn_id, "callId":"web-tool-call",
                    "namespace":"app_ui", "tool":"get_client_info", "arguments":{},
                }));
                let reply = json!({"jsonrpc":"2.0", "id":event["id"],
                    "result":{"success":true,"contentItems":[{"type":"inputText","text":"web-client-test"}]}
                });
                assert_eq!(handle_jsonrpc_to_payload(&ctx, &reply.to_string()).await.unwrap(), None);
            }
            if event["params"]["item"]["id"] == "web-tool-call" {
                assert_eq!(event["params"]["item"]["type"], "clientToolCall");
                timeline.push(event);
            } else if event["method"] == "turn/completed" {
                break;
            }
        }
        assert!(saw_tool);
        assert_eq!(timeline.len(), 2);
        assert_eq!(timeline[1]["params"]["item"]["contentItems"][0]["text"], "web-client-test");
    }).await?;
    assert_eq!(model.requests().len(), 2);
    let history = host_rpc(
        &ctx,
        5,
        "thread/turns/list",
        json!({"threadId":thread_id,"itemsView":"full"}),
    )
    .await?;
    let items = history["result"]["data"][0]["items"]
        .as_array()
        .expect("应返回历史条目");
    let client_tool = items
        .iter()
        .find(|item| item["id"] == "web-tool-call")
        .expect("历史中应包含客户端工具");
    assert_eq!(client_tool["type"], "clientToolCall");
    assert_eq!(client_tool["contentItems"][0]["text"], "web-client-test");
    state.upstream.disconnect(0).await;
    Ok(())
}

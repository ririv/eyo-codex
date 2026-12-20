use super::*;

#[test]
fn native_relay_sends_from_a_resumed_thread_without_a_deep_link() -> anyhow::Result<()> {
    run_host_test(check_native_relay_from_resumed_thread())
}

async fn check_native_relay_from_resumed_thread() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let home = root.path().join(".codex");
    std::fs::create_dir(&home)?;
    let server = start_mock_server().await;
    std::fs::write(
        home.join("config.toml"),
        format!(
            r#"
model = "gpt-5.1"
model_provider = "relay_test"
cli_auth_credentials_store = "file"
[model_providers.relay_test]
name = "Relay Test"
base_url = "{}/v1"
wire_api = "responses"
requires_openai_auth = false
"#,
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
    let (tx, mut rx) = mpsc::unbounded_channel();
    state
        .hub()
        .set_listener_for_connection(0, Arc::new(Events(tx)));
    let init = json!({
        "clientInfo":{"name":"infinity_relay_test","version":"1"},
        "capabilities":{"experimentalApi":true}
    });
    let initialized = host_rpc(&ctx, 299, "initialize", init).await?;
    assert!(initialized.get("result").is_some(), "{initialized}");
    assert_native_conversation_relay(&ctx, &server, &mut rx).await?;
    state.upstream.disconnect(0).await;
    Ok(())
}

async fn assert_native_conversation_relay(
    ctx: &JsonRpcContext,
    server: &wiremock::MockServer,
    rx: &mut mpsc::UnboundedReceiver<Value>,
) -> anyhow::Result<()> {
    let mut request_id = 300;
    let mut threads = Vec::new();
    let seeded = mount_sse_sequence(
        server,
        ["已有来源会话", "已有目标会话"]
            .into_iter()
            .enumerate()
            .map(|(index, text)| {
                let response = format!("seed-{index}");
                sse(vec![
                    ev_response_created(&response),
                    ev_assistant_message("seed-message", text),
                    ev_completed(&response),
                ])
            })
            .collect(),
    )
    .await;
    for _ in 0..2 {
        request_id += 1;
        let created = host_rpc(
            ctx,
            request_id,
            "thread/start",
            json!({"historyMode":"paginated"}),
        )
        .await?;
        let thread = created["result"]["thread"]["id"]
            .as_str()
            .expect("应创建会话")
            .to_owned();
        request_id += 1;
        let turn = host_rpc(
            ctx,
            request_id,
            "turn/start",
            json!({
                "threadId":thread,"input":[{"type":"text","text":"先保留历史"}],
            }),
        )
        .await?;
        assert!(turn.get("result").is_some(), "{turn}");
        let finished = event(rx, "turn/completed").await;
        assert_eq!(finished["params"]["threadId"], thread);
        for method in ["thread/archive", "thread/unarchive"] {
            request_id += 1;
            let response = host_rpc(ctx, request_id, method, json!({"threadId":thread})).await?;
            assert!(response.get("result").is_some(), "{response}");
        }
        assert!(
            ctx.thread_manager
                .get_thread(ThreadId::from_string(&thread)?)
                .await
                .is_err()
        );
        threads.push(thread);
    }
    assert_eq!(seeded.requests().len(), 2);
    let [source, target] = threads.as_slice() else {
        unreachable!("已生成两条会话")
    };
    let resumed = host_rpc(
        ctx,
        310,
        "thread/resume",
        json!({
            "threadId":source,"excludeTurns":true,
        }),
    )
    .await?;
    assert!(resumed.get("result").is_some(), "{resumed}");
    assert!(
        ctx.thread_manager
            .get_thread(ThreadId::from_string(target)?)
            .await
            .is_err()
    );

    let question = "你那边的下一步是什么？";
    let answer = "先补另一会话的单元测试。";
    let model = mount_sse_sequence(
        server,
        vec![
            sse(vec![
                ev_response_created("relay-1"),
                ev_function_call(
                    "relay-call",
                    "send_message_to_thread",
                    &json!({"threadId":target,"prompt":question}).to_string(),
                ),
                ev_completed("relay-1"),
            ]),
            sse(vec![
                ev_response_created("relay-2"),
                ev_assistant_message("target-answer", answer),
                ev_completed("relay-2"),
            ]),
            sse(vec![
                ev_response_created("relay-3"),
                ev_assistant_message("source-answer", "已收到答复。"),
                ev_completed("relay-3"),
            ]),
        ],
    )
    .await;
    let turn = host_rpc(ctx, 311, "turn/start", json!({
        "threadId":source,"input":[{"type":"text","text":format!("帮我问一下已有目标会话：{question}")}],
    })).await?;
    assert!(turn.get("result").is_some(), "{turn}");
    let source_turn_id = turn["result"]["turn"]["id"]
        .as_str()
        .expect("应创建发送轮次");
    let mut relay_events = Vec::new();
    let mut completions = Vec::new();
    timeout(Duration::from_secs(20), async {
        while completions.len() < 2 {
            let message = rx.recv().await.expect("宿主事件流应保持连接");
            let params = &message["params"];
            let item = &params["item"];
            if item["tool"] == "send_message_to_thread"
                || (item["name"] == "incoming_question" && message["method"] == "item/completed")
            {
                relay_events.push(message.clone());
            }
            if message["method"] == "turn/completed" {
                completions.push(message);
            }
        }
    })
    .await?;
    let [first, second] = completions.as_slice() else {
        unreachable!("已收到两个轮次的完成事件");
    };
    assert!(
        first["params"]["threadId"] == *target,
        "目标未收到询问：{:?}",
        model
            .requests()
            .get(1)
            .map(|request| request.inputs_of_type("function_call_output"))
    );
    assert_eq!(second["params"]["threadId"], *source);
    let target_turn_id = first["params"]["turn"]["id"]
        .as_str()
        .expect("新目标轮次应有 ID");
    assert_ne!(target_turn_id, source_turn_id);
    let [started, received, finished] = relay_events.as_slice() else {
        anyhow::bail!("预期有发送开始、目标接收、发送结束三条事件：{relay_events:?}");
    };
    assert_eq!(started["method"], "item/started");
    assert_eq!(started["params"]["turnId"], source_turn_id);
    assert_eq!(started["params"]["item"]["status"], "inProgress");
    assert_eq!(received["method"], "item/completed");
    assert_eq!(received["params"]["threadId"], *target);
    assert_eq!(received["params"]["turnId"], target_turn_id);
    let incoming = &received["params"]["item"];
    assert_eq!(incoming["type"], "functionCallOutput");
    assert_eq!(incoming["namespace"], "conversation");
    let payload: Value =
        serde_json::from_str(incoming["output"].as_str().expect("应是 JSON 文本"))?;
    assert_eq!(payload["fromThreadId"], *source);
    assert_eq!(payload["question"], question);
    assert_eq!(finished["method"], "item/completed");
    assert_eq!(finished["params"]["turnId"], source_turn_id);
    assert_eq!(
        finished["params"]["item"]["id"],
        started["params"]["item"]["id"]
    );
    assert_eq!(finished["params"]["item"]["success"], true);
    for completion in [first, second] {
        assert_eq!(
            completion["params"]["turn"]["status"], "completed",
            "{completion}"
        );
    }
    let requests = model.requests();
    request_id = 311;
    for (thread_id, turn_id, item_id) in [
        (
            source,
            source_turn_id,
            started["params"]["item"]["id"].as_str().unwrap(),
        ),
        (target, target_turn_id, incoming["id"].as_str().unwrap()),
    ] {
        request_id += 1;
        let history = host_rpc(
            ctx,
            request_id,
            "thread/turns/list",
            json!({
                "threadId": thread_id, "itemsView": "full"
            }),
        )
        .await?;
        let turns = history["result"]["data"]
            .as_array()
            .expect("应返回分页历史");
        let replayed = turns
            .iter()
            .find(|turn| turn["id"] == turn_id)
            .expect("历史应保留轮次");
        let items = replayed["items"].as_array().expect("应返回历史条目");
        assert!(items.iter().any(|item| item["id"] == item_id), "{history}");
    }
    assert_eq!(requests.len(), 3);
    assert!(
        requests[0].body_json()["tools"]
            .to_string()
            .contains("send_message_to_thread")
    );
    assert!(
        requests[1]
            .inputs_of_type("function_call_output")
            .iter()
            .any(|item| item["name"] == "incoming_question" && item.to_string().contains(question))
    );
    assert!(!requests[1].body_contains_text("已有来源会话"));
    let output = requests[2]
        .function_call_output_text("relay-call")
        .expect("发送工具应返回答复");
    assert_eq!(
        serde_json::from_str::<Value>(&output)?,
        json!({ "threadId": target, "reply": answer })
    );
    Ok(())
}

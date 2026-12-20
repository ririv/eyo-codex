use super::*;

pub(super) fn responses() -> [String; 4] {
    [
        sse(vec![
            ev_response_created("search-round-1"),
            ev_function_call("search-question", "request_user_input", &json!({
                "questions": [{"id":"confirm", "header":"确认", "question":"继续吗？", "options":[
                    {"label":"继续", "description":"继续测试"}, {"label":"停止", "description":"结束测试"}
                ]}]
            }).to_string()),
            ev_completed("search-round-1"),
        ]),
        sse(vec![
            ev_response_created("search-round-2"),
            ev_assistant_message("search-message-1", "first completed"),
            ev_completed("search-round-2"),
        ]),
        sse(vec![
            ev_response_created("search-round-3"),
            ev_assistant_message("search-message-2", "queued completed"),
            ev_completed("search-round-3"),
        ]),
        sse(vec![
            ev_response_created("search-round-4"),
            ev_assistant_message("search-message-3", "manual completed"),
            ev_completed("search-round-4"),
        ]),
    ]
}

pub(super) async fn assert_next_turn_uses_saved_preference(
    ctx: &JsonRpcContext,
    rx: &mut mpsc::UnboundedReceiver<Value>,
) -> anyhow::Result<()> {
    let state = &ctx.jsonrpc_state;
    let start = host_rpc(
        ctx,
        70,
        "thread/start",
        json!({"model":"gpt-5.1", "modelProvider":"deepseek"}),
    )
    .await?;
    let id = start["result"]["thread"]["id"]
        .as_str()
        .with_context(|| format!("创建搜索测试会话失败：{start}"))?;
    let thread_id = ThreadId::from_string(id)?;
    let first_runtime = ctx.thread_manager.get_thread(thread_id).await?;
    assert!(
        first_runtime
            .config()
            .await
            .model_provider
            .supports_standalone_web_search
    );

    let first = host_rpc(
        ctx,
        71,
        "turn/start",
        json!({
            "threadId":id,
            "input":[{"type":"text","text":"first"}],
            "collaborationMode":{"mode":"plan","settings":{"model":"gpt-5.1",
                "reasoning_effort":"medium","developer_instructions":null}}
        }),
    )
    .await?;
    assert!(first.get("result").is_some(), "{first}");
    let question = event(rx, "item/tool/requestUserInput").await;
    state.deepseek_search_rounds.set_connection(
        infinity_model_provider::connection_settings::WireApi::Responses, false,
    );
    assert!(
        first_runtime
            .config()
            .await
            .model_provider
            .supports_standalone_web_search
    );
    let queued = host_rpc(ctx, 72, "thread/queue/add", json!({"threadId":id,"clientUserMessageId":"search-queued","input":[{"type":"text","text":"queued"}]})).await?;
    assert!(queued.get("result").is_some(), "{queued}");
    state
        .upstream
        .send(
            0,
            JSONRPCMessage::Response(serde_json::from_value(json!({
                "id":question["id"],"result":{"answers":{"confirm":{"answers":["继续"]}}}
            }))?),
        )
        .await
        .map_err(anyhow::Error::msg)?;
    assert_eq!(event(rx, "turn/completed").await["params"]["threadId"], id);
    // 原轮和排队轮属于同一会话，但队列只在新运行实例上执行。
    assert_eq!(event(rx, "turn/completed").await["params"]["threadId"], id);
    let without_search = ctx.thread_manager.get_thread(thread_id).await?;
    assert!(!Arc::ptr_eq(&first_runtime, &without_search));
    assert!(
        !without_search
            .config()
            .await
            .model_provider
            .supports_standalone_web_search
    );

    state.deepseek_search_rounds.set_connection(
        infinity_model_provider::connection_settings::WireApi::Responses, true,
    );
    let next = host_rpc(
        ctx,
        73,
        "turn/start",
        json!({"threadId":id,"input":[{"type":"text","text":"manual"}]}),
    )
    .await?;
    assert!(next.get("result").is_some(), "{next}");
    assert_eq!(event(rx, "turn/completed").await["params"]["threadId"], id);
    let with_search = ctx.thread_manager.get_thread(thread_id).await?;
    assert!(!Arc::ptr_eq(&without_search, &with_search));
    assert!(
        with_search
            .config()
            .await
            .model_provider
            .supports_standalone_web_search
    );
    let turns = host_rpc(
        ctx,
        74,
        "thread/turns/list",
        json!({"threadId":id,"itemsView":"full"}),
    )
    .await?;
    assert!(turns.to_string().contains("first completed"), "{turns}");
    assert!(turns.to_string().contains("queued completed"), "{turns}");
    Ok(())
}

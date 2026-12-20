use crate::domain::session::replay::build_api_turns_from_rollout_items;
use crate::domain::session::turns_cache::CachedThreadTurns;
use crate::domain::session::turns_pagination::ThreadTurnsPage;
use crate::domain::session::turns_pagination::ThreadTurnsPaginationError;
use crate::domain::session::turns_pagination::paginate_thread_turns;
use crate::transport::jsonrpc_v2::INTERNAL_ERROR_CODE;
use crate::transport::jsonrpc_v2::INVALID_PARAMS_ERROR_CODE;
use crate::transport::jsonrpc_v2::JsonRpcContext;
use codex_app_server_protocol as v2;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_app_server_protocol::ThreadItem;
use codex_app_server_protocol::ThreadItemPayload;
use codex_app_server_protocol::ThreadTurnsListResponse;
use codex_app_server_protocol::Turn;
use codex_app_server_protocol::TurnError;
use codex_app_server_protocol::TurnItemsView;
use codex_app_server_protocol::TurnStatus;
use codex_history::RolloutItem;
use codex_protocol::ThreadId;
use codex_protocol::protocol::ThreadHistoryMode;
use codex_thread_store::ItemSortKey;
use codex_thread_store::ListItemsParams;
use codex_thread_store::ListItemsPosition;
use codex_thread_store::ListTurnsParams;
use codex_thread_store::ReadThreadParams;
use codex_thread_store::SortDirection as StoreSortDirection;
use codex_thread_store::StoredThreadItem;
use codex_thread_store::StoredTurn;
use codex_thread_store::StoredTurnItemsView;
use codex_thread_store::StoredTurnStatus;
use codex_thread_store::ThreadStoreError;

const THREAD_TURNS_DEFAULT_LIMIT: usize = 25;
const THREAD_TURNS_MAX_LIMIT: usize = 100;
const THREAD_ITEMS_MAX_LIMIT: usize = 100;

pub async fn handle_thread_turns_list(
    ctx: &JsonRpcContext,
    params: v2::ThreadTurnsListParams,
) -> Result<ThreadTurnsListResponse, JSONRPCErrorError> {
    let raw_thread_id = params.thread_id.clone();
    let mut response = list_thread_turns(ctx, params).await?;
    if let Ok(thread_id) = ThreadId::from_string(raw_thread_id.as_str()) {
        let status = super::runtime_status::read_runtime_status(ctx, thread_id).await;
        interrupt_stale_turns(&mut response.data, &status);
    }
    Ok(response)
}

/// 线程没有运行中的轮次时，历史里未收尾的轮次只能是上次进程异常结束留下的。
fn interrupt_stale_turns(turns: &mut [Turn], status: &v2::ThreadStatus) {
    if matches!(status, v2::ThreadStatus::Active { .. }) {
        return;
    }
    for turn in turns {
        if turn.status == TurnStatus::InProgress {
            turn.status = TurnStatus::Interrupted;
        }
    }
}

async fn list_thread_turns(
    ctx: &JsonRpcContext,
    params: v2::ThreadTurnsListParams,
) -> Result<ThreadTurnsListResponse, JSONRPCErrorError> {
    let thread_id =
        ThreadId::from_string(params.thread_id.as_str()).map_err(|err| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Invalid thread id: {err}"),
            data: None,
        })?;
    let sort_direction = params.sort_direction.unwrap_or(v2::SortDirection::Desc);
    let items_view = params.items_view.unwrap_or(TurnItemsView::Summary);
    let turns_cache = ctx.instances.primary().turns_cache.clone();
    if let Some(cached) = turns_cache.get(params.thread_id.as_str()) {
        match paginate_cached_turns(&cached, &params, sort_direction, items_view) {
            Ok(Some(response)) => return Ok(response),
            Ok(None) => {}
            Err(err) => return Err(map_pagination_error(err)),
        }
    }

    if let Some(response) = load_paginated_thread_turns(ctx, thread_id, &params, items_view).await?
    {
        return Ok(response);
    }

    let items = load_thread_turn_items(ctx, thread_id).await?;
    let turns = build_api_turns_from_rollout_items(&items);
    turns_cache.put(params.thread_id.clone(), turns.clone());
    let turns = turns_with_items_view(turns, items_view);
    let page = paginate_thread_turns(
        &turns,
        params.cursor.as_deref(),
        params.limit,
        sort_direction,
    )
    .map_err(map_pagination_error)?;

    Ok(response_from_page(page))
}

async fn load_paginated_thread_turns(
    ctx: &JsonRpcContext,
    thread_id: ThreadId,
    params: &v2::ThreadTurnsListParams,
    items_view: TurnItemsView,
) -> Result<Option<ThreadTurnsListResponse>, JSONRPCErrorError> {
    let stored_thread = match ctx
        .thread_store
        .read_thread(ReadThreadParams {
            thread_id,
            include_archived: true,
            include_history: false,
        })
        .await
    {
        Ok(thread) => thread,
        Err(ThreadStoreError::ThreadNotFound {
            thread_id: missing_thread_id,
        }) if missing_thread_id == thread_id => return Ok(None),
        Err(ThreadStoreError::InvalidRequest { message })
            if message == format!("no rollout found for thread id {thread_id}") =>
        {
            return Ok(None);
        }
        Err(ThreadStoreError::InvalidRequest { message }) => return Err(invalid_request(message)),
        Err(ThreadStoreError::Unsupported { operation }) => {
            return Err(internal_error(format!(
                "Thread store operation is unsupported: {operation}"
            )));
        }
        Err(err) => return Err(internal_error(format!("Failed to read thread: {err}"))),
    };
    if stored_thread.history_mode != ThreadHistoryMode::Paginated {
        return Ok(None);
    }

    let sort_direction = match params.sort_direction.unwrap_or(v2::SortDirection::Desc) {
        v2::SortDirection::Asc => StoreSortDirection::Asc,
        v2::SortDirection::Desc => StoreSortDirection::Desc,
    };
    // Full 视图由 handler 显式补齐 item，ThreadStore 的 turn 分页只负责 turn 外壳。
    let stored_items_view = match items_view {
        TurnItemsView::NotLoaded | TurnItemsView::Full => StoredTurnItemsView::NotLoaded,
        TurnItemsView::Summary => StoredTurnItemsView::Summary,
    };
    let page = ctx
        .thread_store
        .list_turns(ListTurnsParams {
            thread_id,
            include_archived: true,
            cursor: params.cursor.clone(),
            page_size: thread_turns_page_size(params.limit),
            sort_direction,
            items_view: stored_items_view,
        })
        .await
        .map_err(map_paginated_history_error)?;
    let mut turns = Vec::with_capacity(page.turns.len());
    for stored_turn in page.turns {
        let mut turn = stored_turn_to_api_turn(stored_turn, items_view)?;
        if items_view == TurnItemsView::Full {
            turn.items = load_paginated_turn_items(ctx, thread_id, turn.id.as_str()).await?;
        }
        turns.push(turn);
    }

    Ok(Some(ThreadTurnsListResponse {
        data: turns,
        next_cursor: page.next_cursor,
        backwards_cursor: page.backwards_cursor,
    }))
}

async fn load_paginated_turn_items(
    ctx: &JsonRpcContext,
    thread_id: ThreadId,
    turn_id: &str,
) -> Result<Vec<ThreadItem>, JSONRPCErrorError> {
    let mut cursor = None;
    let mut items = Vec::new();
    loop {
        let page = ctx
            .thread_store
            .list_items(ListItemsParams {
                thread_id,
                turn_id: Some(turn_id.to_string()),
                include_archived: true,
                position: cursor.clone().map(ListItemsPosition::Cursor),
                item_ids: None,
                page_size: THREAD_ITEMS_MAX_LIMIT,
                sort_direction: StoreSortDirection::Asc,
                sort_key: ItemSortKey::CreatedAtOrdinal,
                after_updated_at_ordinal: None,
                before_updated_at_ordinal: None,
            })
            .await
            .map_err(map_paginated_history_error)?;
        for item in page.items {
            items.push(deserialize_stored_thread_item(item)?);
        }
        let Some(next_cursor) = page.next_cursor else {
            return Ok(items);
        };
        if cursor.as_ref() == Some(&next_cursor) {
            return Err(internal_error(format!(
                "Thread store returned a repeated item cursor for turn {turn_id}"
            )));
        }
        cursor = Some(next_cursor);
    }
}

fn stored_turn_to_api_turn(
    turn: StoredTurn,
    items_view: TurnItemsView,
) -> Result<Turn, JSONRPCErrorError> {
    let status = match turn.status {
        StoredTurnStatus::Completed => TurnStatus::Completed,
        StoredTurnStatus::Interrupted => TurnStatus::Interrupted,
        StoredTurnStatus::Failed => TurnStatus::Failed,
        StoredTurnStatus::InProgress => TurnStatus::InProgress,
    };
    let error = turn.error.map(|error| TurnError {
        misalignment: None,
        message: error.message,
        codex_error_info: error.codex_error_info,
        additional_details: error.additional_details,
    });
    let items = turn
        .items
        .into_iter()
        .map(deserialize_stored_thread_item)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Turn {
        id: turn.turn_id,
        root_turn_id: turn.root_turn_id,
        items,
        items_view,
        status,
        error,
        started_at: turn.started_at,
        completed_at: turn.completed_at,
        duration_ms: turn.duration_ms,
    })
}

fn deserialize_stored_thread_item(item: StoredThreadItem) -> Result<ThreadItem, JSONRPCErrorError> {
    let payload = serde_json::from_slice(&item.item_json).map_err(|err| {
        internal_error(format!(
            "Failed to deserialize stored thread item {}: {err}",
            item.item_id
        ))
    })?;
    Ok(ThreadItem {
        payload,
        started_at_ms: item.started_at_ms,
        completed_at_ms: item.completed_at_ms,
    })
}

fn thread_turns_page_size(limit: Option<u32>) -> usize {
    limit
        .map(|value| value as usize)
        .unwrap_or(THREAD_TURNS_DEFAULT_LIMIT)
        .clamp(1, THREAD_TURNS_MAX_LIMIT)
}

fn map_paginated_history_error(err: ThreadStoreError) -> JSONRPCErrorError {
    match err {
        ThreadStoreError::InvalidRequest { message } => invalid_request(message),
        ThreadStoreError::ThreadNotFound { thread_id } => {
            invalid_request(format!("No rollout found for thread id {thread_id}"))
        }
        ThreadStoreError::Unsupported { operation } => internal_error(format!(
            "Thread store operation is unsupported: {operation}"
        )),
        err => internal_error(format!("Failed to list paginated thread history: {err}")),
    }
}

async fn load_thread_turn_items(
    ctx: &JsonRpcContext,
    thread_id: ThreadId,
) -> Result<Vec<RolloutItem>, JSONRPCErrorError> {
    match ctx
        .thread_store
        .read_thread(ReadThreadParams {
            thread_id,
            include_archived: true,
            include_history: true,
        })
        .await
    {
        Ok(stored_thread) => {
            let history = stored_thread.history.ok_or_else(|| {
                internal_error(format!(
                    "Thread store did not return history for thread {thread_id}"
                ))
            })?;
            Ok(history.items)
        }
        Err(ThreadStoreError::ThreadNotFound {
            thread_id: missing_thread_id,
        }) if missing_thread_id == thread_id => load_live_thread_turn_items(ctx, thread_id).await,
        Err(ThreadStoreError::InvalidRequest { message })
            if message == format!("no rollout found for thread id {thread_id}") =>
        {
            load_live_thread_turn_items(ctx, thread_id).await
        }
        Err(ThreadStoreError::InvalidRequest { message }) => Err(invalid_request(message)),
        Err(ThreadStoreError::Unsupported { operation }) => Err(internal_error(format!(
            "Thread store operation is unsupported: {operation}"
        ))),
        Err(err) => Err(internal_error(format!(
            "Failed to read thread turns: {err}"
        ))),
    }
}

async fn load_live_thread_turn_items(
    ctx: &JsonRpcContext,
    thread_id: ThreadId,
) -> Result<Vec<RolloutItem>, JSONRPCErrorError> {
    let thread = ctx
        .thread_manager
        .get_thread(thread_id)
        .await
        .map_err(|_| invalid_request("Thread not found"))?;
    let config_snapshot = thread.config_snapshot().await;
    if config_snapshot.ephemeral {
        return Err(invalid_request(
            "ephemeral threads do not support thread/turns/list",
        ));
    }
    let history = thread
        .load_history(/*include_archived*/ true)
        .await
        .map_err(|err| thread_turns_list_history_load_error(thread_id, err))?;
    Ok(history.items)
}

fn thread_turns_list_history_load_error(
    thread_id: ThreadId,
    err: ThreadStoreError,
) -> JSONRPCErrorError {
    match err {
        ThreadStoreError::InvalidRequest { message }
            if message.starts_with("failed to resolve rollout path `") =>
        {
            invalid_request(format!(
                "thread {thread_id} is not materialized yet; thread/turns/list is unavailable before first user message"
            ))
        }
        ThreadStoreError::InvalidRequest { message } => invalid_request(message),
        ThreadStoreError::Unsupported { operation } => internal_error(format!(
            "Thread store operation is unsupported: {operation}"
        )),
        err => internal_error(format!("Failed to read live thread turns: {err}")),
    }
}

fn invalid_request(message: impl Into<String>) -> JSONRPCErrorError {
    JSONRPCErrorError {
        code: INVALID_PARAMS_ERROR_CODE,
        message: message.into(),
        data: None,
    }
}

fn internal_error(message: impl Into<String>) -> JSONRPCErrorError {
    JSONRPCErrorError {
        code: INTERNAL_ERROR_CODE,
        message: message.into(),
        data: None,
    }
}

fn paginate_cached_turns(
    cached: &CachedThreadTurns,
    params: &v2::ThreadTurnsListParams,
    sort_direction: v2::SortDirection,
    items_view: TurnItemsView,
) -> Result<Option<ThreadTurnsListResponse>, ThreadTurnsPaginationError> {
    let turns = turns_with_items_view(cached.turns.clone(), items_view);
    let page = match paginate_thread_turns(
        &turns,
        params.cursor.as_deref(),
        params.limit,
        sort_direction,
    ) {
        Ok(page) => page,
        Err(ThreadTurnsPaginationError::MissingAnchor) if !cached.is_complete => {
            return Ok(None);
        }
        Err(err) => return Err(err),
    };

    if cached.is_complete {
        return Ok(Some(response_from_page(page)));
    }
    if sort_direction != v2::SortDirection::Desc || page.next_cursor.is_none() {
        return Ok(None);
    }

    Ok(Some(response_from_page(page)))
}

fn turns_with_items_view(mut turns: Vec<Turn>, items_view: TurnItemsView) -> Vec<Turn> {
    for turn in &mut turns {
        match items_view {
            TurnItemsView::NotLoaded => {
                turn.items.clear();
                turn.items_view = TurnItemsView::NotLoaded;
            }
            TurnItemsView::Summary => {
                let first_user_message = turn
                    .items
                    .iter()
                    .find(|item| matches!(&item.payload, ThreadItemPayload::UserMessage { .. }))
                    .cloned();
                let final_agent_message = turn
                    .items
                    .iter()
                    .rev()
                    .find(|item| matches!(&item.payload, ThreadItemPayload::AgentMessage { .. }))
                    .cloned();
                turn.items = match (first_user_message, final_agent_message) {
                    (Some(user_message), Some(agent_message))
                        if user_message.id() != agent_message.id() =>
                    {
                        vec![user_message, agent_message]
                    }
                    (Some(user_message), _) => vec![user_message],
                    (None, Some(agent_message)) => vec![agent_message],
                    (None, None) => Vec::new(),
                };
                turn.items_view = TurnItemsView::Summary;
            }
            TurnItemsView::Full => {
                turn.items_view = TurnItemsView::Full;
            }
        }
    }
    turns
}

fn response_from_page(page: ThreadTurnsPage) -> ThreadTurnsListResponse {
    ThreadTurnsListResponse {
        data: page.turns,
        next_cursor: page.next_cursor,
        backwards_cursor: page.backwards_cursor,
    }
}

fn map_pagination_error(err: ThreadTurnsPaginationError) -> JSONRPCErrorError {
    match err {
        ThreadTurnsPaginationError::InvalidCursor | ThreadTurnsPaginationError::MissingAnchor => {
            JSONRPCErrorError {
                code: INVALID_PARAMS_ERROR_CODE,
                message: err.to_string(),
                data: None,
            }
        }
        ThreadTurnsPaginationError::SerializeCursor(_) => JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: err.to_string(),
            data: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::interrupt_stale_turns;
    use super::thread_turns_list_history_load_error;
    use super::turns_with_items_view;
    use crate::transport::jsonrpc_v2::INVALID_PARAMS_ERROR_CODE;
    use codex_app_server_protocol::ThreadItem;
    use codex_app_server_protocol::ThreadItemPayload;
    use codex_app_server_protocol::ThreadStatus;
    use codex_app_server_protocol::Turn;
    use codex_app_server_protocol::TurnItemsView;
    use codex_app_server_protocol::TurnStatus;
    use codex_app_server_protocol::UserInput;
    use codex_app_server_protocol::WebSearchItem;
    use codex_protocol::ThreadId;
    use codex_thread_store::ThreadStoreError;
    use pretty_assertions::assert_eq;

    fn test_thread_id() -> ThreadId {
        ThreadId::from_string("11111111-1111-4111-8111-111111111111").expect("valid thread id")
    }

    #[test]
    fn summary_view_keeps_user_and_final_agent_message_only() {
        let turns = vec![Turn {
            id: "turn-1".to_string(),
            items: vec![
                ThreadItem::untimed(ThreadItemPayload::UserMessage {
                    id: "user-1".to_string(),
                    client_id: None,
                    content: vec![UserInput::Text {
                        text: "hello".to_string(),
                        text_elements: Vec::new(),
                    }],
                }),
                ThreadItem::untimed(ThreadItemPayload::WebSearch(WebSearchItem {
                    id: "search-1".to_string(),
                    query: "hello".to_string(),
                    action: None,
                    results: None,
                })),
                ThreadItem::untimed(ThreadItemPayload::AgentMessage {
                    id: "agent-1".to_string(),
                    text: "draft".to_string(),
                    phase: None,
                    memory_citation: None,
                    delivery: None,
                    questions: None,
                    moderation: None,
                }),
                ThreadItem::untimed(ThreadItemPayload::AgentMessage {
                    id: "agent-2".to_string(),
                    text: "final".to_string(),
                    phase: None,
                    memory_citation: None,
                    delivery: None,
                    questions: None,
                    moderation: None,
                }),
            ],
            root_turn_id: None,
            items_view: TurnItemsView::Full,
            status: TurnStatus::Completed,
            error: None,
            started_at: None,
            completed_at: None,
            duration_ms: None,
        }];

        let summarized = turns_with_items_view(turns, TurnItemsView::Summary);

        assert_eq!(summarized[0].items_view, TurnItemsView::Summary);
        assert_eq!(
            summarized[0]
                .items
                .iter()
                .map(ThreadItem::id)
                .collect::<Vec<_>>(),
            vec!["user-1", "agent-2"]
        );
    }

    #[test]
    fn not_loaded_view_removes_items() {
        let turns = vec![Turn {
            id: "turn-1".to_string(),
            items: vec![ThreadItem::untimed(ThreadItemPayload::AgentMessage {
                id: "agent-1".to_string(),
                text: "final".to_string(),
                phase: None,
                memory_citation: None,
                delivery: None,
                questions: None,
                moderation: None,
            })],
            root_turn_id: None,
            items_view: TurnItemsView::Full,
            status: TurnStatus::Completed,
            error: None,
            started_at: None,
            completed_at: None,
            duration_ms: None,
        }];

        let not_loaded = turns_with_items_view(turns, TurnItemsView::NotLoaded);

        assert_eq!(not_loaded[0].items_view, TurnItemsView::NotLoaded);
        assert_eq!(not_loaded[0].items, Vec::new());
    }

    #[test]
    fn stale_in_progress_turns_are_interrupted_only_when_thread_is_not_active() {
        let turn = |status| Turn {
            id: "turn-1".to_string(),
            items: Vec::new(),
            root_turn_id: None,
            items_view: TurnItemsView::NotLoaded,
            status,
            error: None,
            started_at: None,
            completed_at: None,
            duration_ms: None,
        };

        let mut active = vec![turn(TurnStatus::InProgress)];
        interrupt_stale_turns(
            &mut active,
            &ThreadStatus::Active {
                active_flags: Vec::new(),
            },
        );
        assert_eq!(active[0].status, TurnStatus::InProgress);

        let mut idle = vec![turn(TurnStatus::InProgress), turn(TurnStatus::Completed)];
        interrupt_stale_turns(&mut idle, &ThreadStatus::Idle);
        assert_eq!(
            idle.iter().map(|turn| turn.status.clone()).collect::<Vec<_>>(),
            vec![TurnStatus::Interrupted, TurnStatus::Completed]
        );
    }

    #[test]
    fn live_history_missing_rollout_reports_unmaterialized_thread() {
        let thread_id = test_thread_id();
        let error = thread_turns_list_history_load_error(
            thread_id,
            ThreadStoreError::InvalidRequest {
                message: "failed to resolve rollout path `/tmp/missing.jsonl`".to_string(),
            },
        );

        assert_eq!(error.code, INVALID_PARAMS_ERROR_CODE);
        assert_eq!(
            error.message,
            format!(
                "thread {thread_id} is not materialized yet; thread/turns/list is unavailable before first user message"
            )
        );
    }

    #[test]
    fn live_history_invalid_request_preserves_message() {
        let error = thread_turns_list_history_load_error(
            test_thread_id(),
            ThreadStoreError::InvalidRequest {
                message: "custom invalid request".to_string(),
            },
        );

        assert_eq!(error.code, INVALID_PARAMS_ERROR_CODE);
        assert_eq!(error.message, "custom invalid request");
    }
}

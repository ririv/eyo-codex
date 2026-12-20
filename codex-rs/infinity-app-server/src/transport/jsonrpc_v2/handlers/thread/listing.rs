use super::mapping::build_thread_from_snapshot;
use super::mapping::build_thread_from_stored_thread;
use super::mapping::map_source_kind;
use crate::transport::jsonrpc_v2::INTERNAL_ERROR_CODE;
use crate::transport::jsonrpc_v2::INVALID_PARAMS_ERROR_CODE;
use crate::transport::jsonrpc_v2::JsonRpcContext;
use codex_app_server_protocol as v2;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_app_server_protocol::ThreadListResponse;
use codex_app_server_protocol::ThreadLoadedListResponse;
use codex_app_server_protocol::ThreadReadResponse;
use codex_protocol::ThreadId;
use codex_thread_store::ListThreadsParams;
use codex_thread_store::ReadThreadParams;
use codex_thread_store::SortDirection;
use codex_thread_store::ThreadRelationFilter;
use codex_thread_store::ThreadSortKey;
use codex_thread_store::ThreadStoreError;
use codex_utils_absolute_path::AbsolutePathBuf;
use std::path::PathBuf;

pub async fn handle_thread_list(
    ctx: &JsonRpcContext,
    params: v2::ThreadListParams,
) -> Result<ThreadListResponse, JSONRPCErrorError> {
    if params.current_account_only || params.attached_to_thread_id.is_some() {
        return Err(JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: "Account-scoped and attached thread filters are not supported by Infinity"
                .to_string(),
            data: None,
        });
    }
    if params.archived == Some(true) {
        return Err(JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: "Archived threads not supported on mobile".to_string(),
            data: None,
        });
    }

    let sort_key = match params.sort_key.unwrap_or(v2::ThreadSortKey::UpdatedAt) {
        v2::ThreadSortKey::CreatedAt => ThreadSortKey::CreatedAt,
        v2::ThreadSortKey::UpdatedAt => ThreadSortKey::UpdatedAt,
        v2::ThreadSortKey::RecencyAt => ThreadSortKey::RecencyAt,
        v2::ThreadSortKey::SectionPosition => ThreadSortKey::SectionPosition,
    };
    let sort_direction = match params.sort_direction.unwrap_or(v2::SortDirection::Desc) {
        v2::SortDirection::Asc => SortDirection::Asc,
        v2::SortDirection::Desc => SortDirection::Desc,
    };

    let sources = params
        .source_kinds
        .as_ref()
        .filter(|kinds| !kinds.is_empty())
        .map(|kinds| {
            kinds
                .iter()
                .filter_map(|kind| map_source_kind(*kind))
                .collect::<Vec<_>>()
        })
        .unwrap_or_else(|| codex_core::INTERACTIVE_SESSION_SOURCES.to_vec());

    let providers = params
        .model_providers
        .clone()
        .filter(|providers| !providers.is_empty());

    let page_size = params.limit.unwrap_or(25) as usize;
    let cwd_filters = normalize_thread_list_cwd_filters(params.cwd)?;
    let relation_filter = thread_relation_filter(
        params.parent_thread_id.as_deref(),
        params.ancestor_thread_id.as_deref(),
    )?;

    let page = ctx
        .thread_store
        .list_threads(ListThreadsParams {
            page_size,
            cursor: params.cursor,
            sort_key,
            sort_direction,
            allowed_sources: sources,
            model_providers: providers,
            cwd_filters,
            section: params.section_id,
            project_id: params.project_id,
            archived: false,
            search_term: params.search_term,
            relation_filter,
            use_state_db_only: params.use_state_db_only,
        })
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("Failed to list threads: {err}"),
            data: None,
        })?;

    let mut data = Vec::with_capacity(page.items.len());
    for stored in page.items {
        let status = super::runtime_status::read_runtime_status(ctx, stored.thread_id).await;
        let mut thread = build_thread_from_stored_thread(&stored, /*loaded*/ false);
        thread.status = status;
        data.push(thread);
    }

    Ok(ThreadListResponse {
        data,
        next_cursor: page.next_cursor,
        backwards_cursor: None,
        read_states: None,
    })
}

fn thread_relation_filter(
    parent_thread_id: Option<&str>,
    ancestor_thread_id: Option<&str>,
) -> Result<Option<ThreadRelationFilter>, JSONRPCErrorError> {
    if parent_thread_id.is_some() && ancestor_thread_id.is_some() {
        return Err(JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: "parentThreadId and ancestorThreadId are mutually exclusive".to_string(),
            data: None,
        });
    }

    let parse_thread_id = |value: &str, field: &str| {
        ThreadId::from_string(value).map_err(|err| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Invalid {field}: {err}"),
            data: None,
        })
    };
    match (parent_thread_id, ancestor_thread_id) {
        (Some(parent), None) => parse_thread_id(parent, "parent thread id")
            .map(ThreadRelationFilter::DirectChildrenOf)
            .map(Some),
        (None, Some(ancestor)) => parse_thread_id(ancestor, "ancestor thread id")
            .map(ThreadRelationFilter::DescendantsOf)
            .map(Some),
        (None, None) => Ok(None),
        (Some(_), Some(_)) => unreachable!("mutual exclusion is checked above"),
    }
}

fn normalize_thread_list_cwd_filters(
    cwd: Option<v2::ThreadListCwdFilter>,
) -> Result<Option<Vec<PathBuf>>, JSONRPCErrorError> {
    let Some(cwd) = cwd else {
        return Ok(None);
    };

    let cwds = match cwd {
        v2::ThreadListCwdFilter::One(cwd) => vec![cwd],
        v2::ThreadListCwdFilter::Many(cwds) => cwds,
    };
    let mut normalized_cwds = Vec::with_capacity(cwds.len());
    for cwd in cwds {
        let cwd = AbsolutePathBuf::relative_to_current_dir(cwd.as_str())
            .map(AbsolutePathBuf::into_path_buf)
            .map_err(|err| JSONRPCErrorError {
                code: INVALID_PARAMS_ERROR_CODE,
                message: format!("invalid thread/list cwd filter `{cwd}`: {err}"),
                data: None,
            })?;
        normalized_cwds.push(cwd);
    }
    Ok(Some(normalized_cwds))
}

pub async fn handle_thread_read(
    ctx: &JsonRpcContext,
    params: v2::ThreadReadParams,
) -> Result<ThreadReadResponse, JSONRPCErrorError> {
    if params.include_turns {
        return Err(JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message:
                "Full-history reads are deprecated; use thread/turns/list and thread/items/list"
                    .to_string(),
            data: None,
        });
    }
    let thread_id =
        ThreadId::from_string(params.thread_id.as_str()).map_err(|err| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Invalid thread id: {err}"),
            data: None,
        })?;

    let loaded_thread = ctx.thread_manager.get_thread(thread_id).await.ok();
    let mut thread = match ctx
        .thread_store
        .read_thread(ReadThreadParams {
            thread_id,
            include_archived: true,
            include_history: false,
        })
        .await
    {
        Ok(stored_thread) => {
            build_thread_from_stored_thread(&stored_thread, loaded_thread.is_some())
        }
        Err(ThreadStoreError::ThreadNotFound {
            thread_id: missing_thread_id,
        }) if missing_thread_id == thread_id => {
            if let Some(loaded_thread) = loaded_thread.as_ref() {
                let snapshot = loaded_thread.config_snapshot().await;
                build_thread_from_snapshot(thread_id, Some(&snapshot), None, None, None, true)
            } else {
                return Err(JSONRPCErrorError {
                    code: INVALID_PARAMS_ERROR_CODE,
                    message: "Thread not found".to_string(),
                    data: None,
                });
            }
        }
        Err(ThreadStoreError::ThreadNotFound { .. }) => {
            return Err(JSONRPCErrorError {
                code: INVALID_PARAMS_ERROR_CODE,
                message: "Thread not found".to_string(),
                data: None,
            });
        }
        Err(ThreadStoreError::InvalidRequest { message }) => {
            return Err(JSONRPCErrorError {
                code: INVALID_PARAMS_ERROR_CODE,
                message,
                data: None,
            });
        }
        Err(err) => {
            return Err(JSONRPCErrorError {
                code: INTERNAL_ERROR_CODE,
                message: format!("Failed to read thread: {err}"),
                data: None,
            });
        }
    };

    thread.status = super::runtime_status::read_runtime_status(ctx, thread_id).await;
    Ok(ThreadReadResponse {
        thread,
        read_state: None,
    })
}

pub async fn handle_thread_loaded_list(
    ctx: &JsonRpcContext,
    params: v2::ThreadLoadedListParams,
) -> Result<ThreadLoadedListResponse, JSONRPCErrorError> {
    let thread_ids = ctx.thread_manager.list_thread_ids().await;
    let mut ids = thread_ids
        .into_iter()
        .map(|id| id.to_string())
        .collect::<Vec<_>>();
    ids.sort();

    let start = params
        .cursor
        .as_ref()
        .and_then(|cursor| cursor.parse::<usize>().ok())
        .unwrap_or(0);
    let limit = params
        .limit
        .map(|limit| limit as usize)
        .unwrap_or(ids.len());
    let end = std::cmp::min(start + limit, ids.len());

    let data = if start < ids.len() {
        ids[start..end].to_vec()
    } else {
        Vec::new()
    };

    let next_cursor = if end < ids.len() {
        Some(end.to_string())
    } else {
        None
    };

    Ok(ThreadLoadedListResponse { data, next_cursor })
}

pub async fn handle_thread_unsubscribe(
    ctx: &JsonRpcContext,
    connection_id: u64,
    params: v2::ThreadUnsubscribeParams,
) -> Result<v2::ThreadUnsubscribeResponse, JSONRPCErrorError> {
    let thread_id =
        ThreadId::from_string(params.thread_id.as_str()).map_err(|err| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Invalid thread id: {err}"),
            data: None,
        })?;
    if ctx.thread_manager.get_thread(thread_id).await.is_err() {
        return Ok(v2::ThreadUnsubscribeResponse {
            status: v2::ThreadUnsubscribeStatus::NotLoaded,
        });
    }

    let removed = ctx
        .jsonrpc_state
        .remove_connection_thread_subscription(connection_id, params.thread_id.as_str());
    Ok(v2::ThreadUnsubscribeResponse {
        status: if removed {
            v2::ThreadUnsubscribeStatus::Unsubscribed
        } else {
            v2::ThreadUnsubscribeStatus::NotSubscribed
        },
    })
}

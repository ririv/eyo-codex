//! 标准协议交由上游处理；新一轮启动须先遵守宿主会话模型切换的准入约束。

use super::{JsonRpcContext, PARSE_ERROR_CODE, UNIFFI_CONNECTION_ID, handlers, jsonrpc_error};
use codex_app_server_protocol::{JSONRPCErrorError, JSONRPCMessage, RequestId};
use codex_protocol::ThreadId;

pub async fn handle_jsonrpc_to_payload(
    ctx: &JsonRpcContext,
    payload: &str,
) -> Result<Option<String>, crate::transport::error::RpcBridgeError> {
    handle_jsonrpc_to_payload_for_connection(ctx, payload, UNIFFI_CONNECTION_ID).await
}

pub async fn handle_jsonrpc_to_payload_for_connection(
    ctx: &JsonRpcContext,
    payload: &str,
    connection_id: u64,
) -> Result<Option<String>, crate::transport::error::RpcBridgeError> {
    let message = match serde_json::from_str::<JSONRPCMessage>(payload) {
        Ok(message) => message,
        Err(error) => {
            return Ok(Some(serde_json::to_string(&jsonrpc_error(
                RequestId::Integer(0),
                JSONRPCErrorError {
                    code: PARSE_ERROR_CODE,
                    message: error.to_string(),
                    data: None,
                },
            ))?));
        }
    };
    let reply = match message {
        JSONRPCMessage::Request(request) if request.method.starts_with("ext/") => {
            Some(handlers::ext::dispatch(ctx, request, connection_id).await)
        }
        JSONRPCMessage::Request(request) => Some(forward(ctx, connection_id, request).await),
        message
            if ctx
                .jsonrpc_state
                .app_ui_tools
                .accept_reply(connection_id, &message) =>
        {
            None
        }
        message => {
            ctx.jsonrpc_state
                .upstream
                .send(connection_id, message)
                .await
                .map_err(|error| {
                    crate::transport::error::RpcBridgeError::Internal(error.to_string())
                })?;
            None
        }
    };
    reply
        .map(|reply| serde_json::to_string(&reply).map_err(Into::into))
        .transpose()
}

async fn forward(
    ctx: &JsonRpcContext,
    connection_id: u64,
    mut request: codex_app_server_protocol::JSONRPCRequest,
) -> JSONRPCMessage {
    use super::project_workspaces as projects;
    let state = &ctx.jsonrpc_state;
    #[cfg(feature = "desktop")]
    if request.method == "skills/extraRoots/set"
        && let (Some(root), Some(params)) = (state.frontend_skills.get(), request.params.as_mut())
    {
        crate::platform::desktop::frontend_skills::include_in_extra_roots(params, root);
    }
    if state.initialized(connection_id) {
        super::deepseek_search::prepare_request(ctx, &mut request).await;
    }
    if state.initialized(connection_id)
        && matches!(
            request.method.as_str(),
            "thread/read" | "thread/resume" | "thread/turns/list"
        )
    {
        let thread_id = request
            .params
            .as_ref()
            .and_then(|params| params.get("threadId"))
            .and_then(|id| id.as_str())
            .and_then(|id| ThreadId::from_string(id).ok());
        let method = request.method.clone();
        let mut reply = state.upstream.request(connection_id, request).await;
        if let (Some(thread_id), JSONRPCMessage::Response(response)) = (thread_id, &mut reply)
            && let Err(error) = super::agent_task_presentation::project_history(
                ctx,
                thread_id,
                &method,
                &mut response.result,
            )
            .await
        {
            return jsonrpc_error(
                response.id.clone(),
                JSONRPCErrorError {
                    code: super::INTERNAL_ERROR_CODE,
                    message: format!("无法读取父代理任务：{error}"),
                    data: None,
                },
            );
        }
        return reply;
    }
    if matches!(request.method.as_str(), "project/update" | "project/delete")
        && state.initialized(connection_id)
    {
        let _gate = state.project_updates.write().await;
        if request.method == "project/update" {
            return projects::update(ctx, connection_id, request).await;
        }
        return state.upstream.request(connection_id, request).await;
    }
    if !state.initialized(connection_id)
        || !matches!(
            request.method.as_str(),
            "thread/start" | "turn/start" | "thread/queue/start" | "thread/queue/add"
        )
    {
        return state.upstream.request(connection_id, request).await;
    }
    let _gate = state.project_updates.read().await;
    let requested_id = request
        .params
        .as_ref()
        .and_then(|params| params.get("threadId"))
        .and_then(|id| id.as_str())
        .and_then(|id| ThreadId::from_string(id).ok());
    let id =
        requested_id.filter(|id| state.connection_subscribed_to(connection_id, &id.to_string()));
    let launches_turn = matches!(request.method.as_str(), "turn/start" | "thread/queue/start");
    let submission_id = if launches_turn { requested_id } else { id };
    let _lease = if let Some(thread_id) = submission_id {
        let lease = if launches_turn {
            match super::deepseek_search_rounds::admit_turn(
                state,
                thread_id,
                connection_id,
                id.is_some(),
            )
            .await
            {
                Ok(lease) => lease,
                Err(error) => return jsonrpc_error(request.id, error),
            }
        } else {
            let Some(lease) = state.workspace_admission.try_submit(thread_id) else {
                return jsonrpc_error(request.id, projects::busy_error());
            };
            lease
        };
        if let Some(reason) = id.and_then(|id| state.workspace_admission.restore_error(id)) {
            return jsonrpc_error(request.id, projects::error(reason));
        }
        Some(lease)
    } else {
        None
    };
    if launches_turn && requested_id.is_some_and(|id| !state.model_selections.allows_turn_start(id))
    {
        return jsonrpc_error(request.id, super::model_selection::blocked());
    }
    if let Err(error) = projects::prepare_request(ctx, &mut request, id).await {
        return jsonrpc_error(request.id, error);
    }
    let thread = match id {
        Some(id) => match ctx.thread_manager.get_thread(id).await {
            Ok(thread) => Some(thread),
            Err(err) => return jsonrpc_error(request.id, projects::error(err)),
        },
        None => None,
    };
    if let Err(error) =
        super::local_execution::prepare_request(ctx, &mut request, thread.as_deref()).await
    {
        return jsonrpc_error(request.id, error);
    }
    state.upstream.request(connection_id, request).await
}

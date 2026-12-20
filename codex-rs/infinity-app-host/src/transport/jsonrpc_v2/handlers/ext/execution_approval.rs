use codex_app_server_protocol::{JSONRPCErrorError, JSONRPCMessage, RequestId};
use codex_protocol::ThreadId;
use infinity_execution_environments::actions::Decision;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::transport::jsonrpc_v2::{
    INVALID_REQUEST_ERROR_CODE, JsonRpcContext, UNIFFI_CONNECTION_ID, jsonrpc_error,
    jsonrpc_response,
};

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(super) enum Request {
    Decide {
        thread_id: ThreadId,
        request_id: Uuid,
        decision: Decision,
    },
    AcknowledgeBinding {
        thread_id: ThreadId,
        revision: Uuid,
    },
}

impl Request {
    fn thread(&self) -> ThreadId {
        match self {
            Self::Decide { thread_id, .. } | Self::AcknowledgeBinding { thread_id, .. } => {
                *thread_id
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(super) enum NativeReply {
    Claim { request_id: Uuid },
    Connected { request_id: Uuid },
    Failed { request_id: Uuid, reason: String },
}

fn response(id: RequestId, result: Result<Value, &'static str>) -> JSONRPCMessage {
    match result {
        Ok(value) => jsonrpc_response(id, value),
        Err(message) => jsonrpc_error(
            id,
            JSONRPCErrorError {
                code: INVALID_REQUEST_ERROR_CODE,
                message: message.to_owned(),
                data: None,
            },
        ),
    }
}

pub(super) async fn handle(
    ctx: &JsonRpcContext,
    id: RequestId,
    connection: u64,
    request: Request,
) -> JSONRPCMessage {
    let thread_id = request.thread();
    if connection != UNIFFI_CONNECTION_ID
        || !ctx.jsonrpc_state.initialized(connection)
        || !ctx
            .jsonrpc_state
            .connection_subscribed_to(connection, &thread_id.to_string())
    {
        return response(id, Err("当前客户端没有订阅此会话"));
    }
    let state = &ctx.jsonrpc_state.execution_approvals;
    let result = match request {
        Request::Decide {
            request_id,
            decision,
            ..
        } => {
            async {
                let pending = state.snapshot(thread_id).ok_or("执行环境确认已结束")?;
                let thread = ctx
                    .thread_manager
                    .get_thread(thread_id)
                    .await
                    .map_err(|_| "会话已关闭")?;
                if thread
                    .current_turn_environment_selections(&pending.turn_id)
                    .await
                    .is_none()
                {
                    return Err("发起确认的轮次已结束");
                }
                state.decide(thread_id, request_id, decision)?;
                Ok(json!({}))
            }
            .await
        }
        Request::AcknowledgeBinding { revision, .. } => {
            state.acknowledge_binding(thread_id, revision);
            Ok(json!({}))
        }
    };
    response(id, result)
}

pub(super) fn native(
    ctx: &JsonRpcContext,
    id: RequestId,
    connection: u64,
    reply: NativeReply,
) -> JSONRPCMessage {
    if connection != UNIFFI_CONNECTION_ID || !ctx.jsonrpc_state.initialized(connection) {
        return response(id, Err("原生连接控制只接受本机宿主"));
    }
    let state = &ctx.jsonrpc_state.execution_approvals;
    let result = match reply {
        NativeReply::Claim { request_id } => Ok(json!({"claimed":state.claim_native(request_id)})),
        NativeReply::Connected { request_id } => {
            state.native_result(request_id, Ok(())).map(|()| json!({}))
        }
        NativeReply::Failed { request_id, reason } => state
            .native_result(request_id, Err(reason))
            .map(|()| json!({})),
    };
    response(id, result)
}

//! Infinity 自定义请求核对接口，不属于上游 app-server 协议。

use crate::transport::jsonrpc_v2::JsonRpcContext;
use crate::transport::jsonrpc_v2::UNIFFI_CONNECTION_ID;
use crate::transport::jsonrpc_v2::timeline_presentation;
use crate::transport::jsonrpc_v2::execution_approval::{BindingUpdate, PendingApproval};
use crate::transport::jsonrpc_v2::jsonrpc_response;
use crate::transport::jsonrpc_v2::state::InteractionReference;
use codex_app_server_protocol::JSONRPCMessage;
use codex_app_server_protocol::RequestId;
use codex_protocol::ThreadId;
use serde::Deserialize;
use serde::Serialize;
use std::collections::HashSet;
use uuid::Uuid;

#[derive(Deserialize)]
pub(super) struct Params {
    requests: Vec<InteractionReference>,
}

#[derive(Serialize)]
struct Response {
    resolved: Vec<InteractionReference>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RestoreParams {
    thread_ids: Vec<ThreadId>,
}

#[derive(Serialize)]
#[serde(tag = "kind", content = "payload", rename_all = "camelCase")]
enum HostInteractionPayload {
    ExecutionApproval(PendingApproval),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HostInteraction {
    thread_id: ThreadId,
    request_id: Uuid,
    #[serde(flatten)]
    payload: HostInteractionPayload,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RestoredInteractions {
    requests: Vec<serde_json::Value>,
    // 客户端只凭待办身份即可提示用户；完整表单按 kind 消费 payload。
    host_requests: Vec<HostInteraction>,
    execution_bindings: Vec<ExecutionBinding>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExecutionBinding {
    thread_id: ThreadId,
    #[serde(flatten)]
    update: BindingUpdate,
}

pub(super) fn restore(
    ctx: &JsonRpcContext,
    id: RequestId,
    connection_id: u64,
    params: RestoreParams,
) -> JSONRPCMessage {
    let state = &ctx.jsonrpc_state;
    let mut seen = HashSet::new();
    let thread_ids: Vec<_> = params
        .thread_ids
        .into_iter()
        .filter(|id| seen.insert(*id))
        .collect();
    let mut restored = RestoredInteractions {
        requests: state
            .pending_interactions(connection_id, &thread_ids)
            .into_iter()
            .map(|request| {
                let mut value = serde_json::to_value(request).expect("上游待办可序列化");
                timeline_presentation::project_event(&mut value);
                value
            })
            .collect(),
        host_requests: Vec::new(),
        execution_bindings: Vec::new(),
    };
    if connection_id == UNIFFI_CONNECTION_ID && state.initialized(connection_id) {
        for thread_id in thread_ids {
            if !state.connection_subscribed_to(connection_id, &thread_id.to_string()) {
                continue;
            }
            if let Some(pending) = state.execution_approvals.snapshot(thread_id) {
                restored.host_requests.push(HostInteraction {
                    thread_id,
                    request_id: pending.request_id,
                    payload: HostInteractionPayload::ExecutionApproval(pending),
                });
            }
            if let Some(update) = state.execution_approvals.binding(thread_id) {
                restored
                    .execution_bindings
                    .push(ExecutionBinding { thread_id, update });
            }
        }
    }
    jsonrpc_response(id, restored)
}

pub(super) fn handle(
    ctx: &JsonRpcContext,
    id: RequestId,
    connection_id: u64,
    params: Params,
) -> JSONRPCMessage {
    jsonrpc_response(
        id,
        Response {
            resolved: ctx
                .jsonrpc_state
                .resolved_interactions(connection_id, params.requests),
        },
    )
}

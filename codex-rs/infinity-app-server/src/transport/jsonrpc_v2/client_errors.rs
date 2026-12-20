//! 客户端错误回复的终态处理；不伪造用户输入或授权，不重放请求。

use super::JsonRpcContext;
use super::PendingRequest;
use codex_app_server_protocol::JSONRPCError;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_protocol::ThreadId;
use codex_protocol::approvals::ElicitationAction;
use codex_protocol::dynamic_tools::DynamicToolCallOutputContentItem;
use codex_protocol::dynamic_tools::DynamicToolResponse;
use codex_protocol::protocol::Op;
use codex_protocol::protocol::ReviewDecision;
use codex_protocol::request_user_input::RequestUserInputResponse;
use std::collections::HashMap;

pub(super) async fn handle_client_error(
    ctx: &JsonRpcContext,
    error: JSONRPCError,
    connection_id: u64,
) {
    let Some(pending) = ctx.jsonrpc_state.take_pending(&error.id, connection_id) else {
        return;
    };
    // 错误正文可以包含外部内容，诊断只记录请求身份与错误码。
    log::warn!(
        "client request rejected id={} code={}",
        error.id,
        error.error.code
    );
    let (thread_id, op) = rejected_request(pending, error.error);
    let Ok(thread) = ctx.thread_manager.get_thread(thread_id).await else {
        log::warn!("client error response has no loaded thread thread={thread_id}");
        return;
    };
    if thread.submit(op).await.is_err() {
        log::warn!("client error response rejected by core thread={thread_id}");
    }
}

fn rejected_request(pending: PendingRequest, error: JSONRPCErrorError) -> (ThreadId, Op) {
    let reason = format!("Client request failed ({}): {}", error.code, error.message);
    match pending {
        PendingRequest::CommandApproval {
            thread_id,
            item_id,
            params,
        } => (
            thread_id,
            Op::ExecApproval {
                id: item_id,
                turn_id: Some(params.turn_id),
                decision: ReviewDecision::denied(reason),
            },
        ),
        PendingRequest::FileChangeApproval {
            thread_id, item_id, ..
        } => (
            thread_id,
            Op::PatchApproval {
                id: item_id,
                decision: ReviewDecision::denied(reason),
            },
        ),
        // 沿用上游 app-server 的 RPC 错误语义：空回答结束原轮次等待，不替用户选择选项。
        PendingRequest::ToolUserInput { thread_id, params } => (
            thread_id,
            Op::UserInputAnswer {
                id: params.turn_id,
                response: RequestUserInputResponse {
                    answers: HashMap::new(),
                },
            },
        ),
        PendingRequest::DynamicToolCall { request, .. } => (
            request.thread_id,
            Op::DynamicToolResponse {
                id: request.call_id,
                response: DynamicToolResponse {
                    success: false,
                    content_items: vec![DynamicToolCallOutputContentItem::InputText {
                        text: reason,
                    }],
                },
            },
        ),
        // MCP 的交互终态是取消/拒绝/接受，不把 RPC 错误误当成已接受的表单。
        PendingRequest::McpServerElicitation {
            thread_id,
            server_name,
            request_id,
            ..
        } => (
            thread_id,
            Op::ResolveElicitation {
                server_name,
                request_id,
                decision: ElicitationAction::Cancel,
                content: None,
                meta: None,
            },
        ),
    }
}

#[cfg(test)]
#[path = "client_errors_tests.rs"]
mod tests;

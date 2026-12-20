use crate::transport::jsonrpc_v2::JsonRpcContext;
use crate::transport::jsonrpc_v2::PendingRequest;
use codex_app_server_protocol as v2;
use codex_app_server_protocol::CommandExecutionApprovalDecision;
use codex_app_server_protocol::CommandExecutionRequestApprovalResponse;
use codex_app_server_protocol::FileChangeApprovalDecision;
use codex_app_server_protocol::FileChangeRequestApprovalResponse;
use codex_app_server_protocol::JSONRPCResponse;
use codex_app_server_protocol::ToolRequestUserInputResponse as V2ToolRequestUserInputResponse;
use codex_protocol::ThreadId;
use codex_protocol::dynamic_tools::DynamicToolResponse;
use codex_protocol::protocol::Op;
use codex_protocol::request_user_input::RequestUserInputResponse;
use log::error;

pub(crate) async fn handle_response(
    ctx: &JsonRpcContext,
    response: JSONRPCResponse,
    connection_id: u64,
) {
    let Some(pending) = ctx.jsonrpc_state.take_pending(&response.id, connection_id) else {
        return;
    };

    match pending {
        PendingRequest::CommandApproval {
            thread_id, item_id, ..
        } => {
            let decision = match serde_json::from_value::<CommandExecutionRequestApprovalResponse>(
                response.result,
            ) {
                Ok(parsed) => parsed.decision,
                Err(err) => {
                    error!("Failed to parse command approval response: {err}");
                    return;
                }
            };
            let decision = map_command_approval_decision(decision);
            submit_approval(ctx, thread_id, item_id, decision);
        }
        PendingRequest::FileChangeApproval {
            thread_id, item_id, ..
        } => {
            let decision = match serde_json::from_value::<FileChangeRequestApprovalResponse>(
                response.result,
            ) {
                Ok(parsed) => parsed.decision,
                Err(err) => {
                    error!("Failed to parse file change approval response: {err}");
                    return;
                }
            };
            let approved = matches!(
                decision,
                FileChangeApprovalDecision::Accept | FileChangeApprovalDecision::AcceptForSession
            );
            submit_patch_approval(ctx, thread_id, item_id, approved);
        }
        PendingRequest::ToolUserInput { thread_id, params } => {
            let response =
                match serde_json::from_value::<V2ToolRequestUserInputResponse>(response.result) {
                    Ok(parsed) => parsed,
                    Err(err) => {
                        error!("Failed to parse tool user input response: {err}");
                        return;
                    }
                };
            let core_response = RequestUserInputResponse {
                answers: response
                    .answers
                    .into_iter()
                    .map(|(key, value)| {
                        (
                            key,
                            codex_protocol::request_user_input::RequestUserInputAnswer {
                                answers: value.answers,
                            },
                        )
                    })
                    .collect(),
            };
            submit_user_input_answer(ctx, thread_id, *params, core_response);
        }
        PendingRequest::DynamicToolCall { request, .. } => {
            let response =
                match serde_json::from_value::<v2::DynamicToolCallResponse>(response.result) {
                    Ok(parsed) => parsed,
                    Err(err) => {
                        error!("Failed to parse dynamic tool response: {err}");
                        return;
                    }
                };
            let core_response = DynamicToolResponse {
                content_items: response.content_items.into_iter().map(Into::into).collect(),
                success: response.success,
            };
            submit_dynamic_tool_response(ctx, request.thread_id, request.call_id, core_response);
        }
        PendingRequest::McpServerElicitation {
            thread_id,
            server_name,
            request_id,
            ..
        } => {
            let response = match serde_json::from_value::<v2::McpServerElicitationRequestResponse>(
                response.result,
            ) {
                Ok(parsed) => parsed,
                Err(err) => {
                    error!("Failed to parse MCP elicitation response: {err}");
                    return;
                }
            };
            submit_mcp_server_elicitation_response(
                ctx,
                thread_id,
                server_name,
                request_id,
                response,
            );
        }
    }
}

fn map_command_approval_decision(
    decision: CommandExecutionApprovalDecision,
) -> codex_protocol::protocol::ReviewDecision {
    match decision {
        CommandExecutionApprovalDecision::Accept => {
            codex_protocol::protocol::ReviewDecision::Approved
        }
        CommandExecutionApprovalDecision::AcceptForSession => {
            codex_protocol::protocol::ReviewDecision::ApprovedForSession
        }
        CommandExecutionApprovalDecision::AcceptWithExecpolicyAmendment {
            execpolicy_amendment,
        } => codex_protocol::protocol::ReviewDecision::ApprovedExecpolicyAmendment {
            proposed_execpolicy_amendment: execpolicy_amendment.into_core(),
        },
        CommandExecutionApprovalDecision::ApplyNetworkPolicyAmendment {
            network_policy_amendment,
        } => codex_protocol::protocol::ReviewDecision::NetworkPolicyAmendment {
            network_policy_amendment: network_policy_amendment.into_core(),
        },
        CommandExecutionApprovalDecision::Decline => {
            codex_protocol::protocol::ReviewDecision::denied("user declined command execution")
        }
        CommandExecutionApprovalDecision::Cancel => codex_protocol::protocol::ReviewDecision::Abort,
    }
}

fn submit_approval(
    ctx: &JsonRpcContext,
    thread_id: ThreadId,
    item_id: String,
    decision: codex_protocol::protocol::ReviewDecision,
) {
    let thread_manager = ctx.thread_manager.clone();
    let handle = ctx.rt_handle.clone();
    handle.spawn(async move {
        if let Ok(thread) = thread_manager.get_thread(thread_id).await {
            let _ = thread
                .submit(Op::ExecApproval {
                    id: item_id,
                    turn_id: None,
                    decision,
                })
                .await;
        }
    });
}

fn submit_patch_approval(
    ctx: &JsonRpcContext,
    thread_id: ThreadId,
    item_id: String,
    approved: bool,
) {
    let thread_manager = ctx.thread_manager.clone();
    let handle = ctx.rt_handle.clone();
    handle.spawn(async move {
        if let Ok(thread) = thread_manager.get_thread(thread_id).await {
            let decision = if approved {
                codex_protocol::protocol::ReviewDecision::Approved
            } else {
                codex_protocol::protocol::ReviewDecision::denied("user declined patch application")
            };
            let _ = thread
                .submit(Op::PatchApproval {
                    id: item_id,
                    decision,
                })
                .await;
        }
    });
}

fn submit_user_input_answer(
    ctx: &JsonRpcContext,
    thread_id: ThreadId,
    params: v2::ToolRequestUserInputParams,
    response: RequestUserInputResponse,
) {
    let thread_manager = ctx.thread_manager.clone();
    let handle = ctx.rt_handle.clone();
    handle.spawn(async move {
        if let Ok(thread) = thread_manager.get_thread(thread_id).await {
            let _ = thread.submit(user_input_answer(params, response)).await;
        }
    });
}

fn user_input_answer(
    params: v2::ToolRequestUserInputParams,
    response: RequestUserInputResponse,
) -> Op {
    // Core 的等待表按 turn id 建索引；item id 只用于客户端展示与工具生命周期。
    Op::UserInputAnswer {
        id: params.turn_id,
        response,
    }
}

#[cfg(test)]
#[path = "approvals_tests.rs"]
mod tests;

fn submit_dynamic_tool_response(
    ctx: &JsonRpcContext,
    thread_id: ThreadId,
    call_id: String,
    response: DynamicToolResponse,
) {
    let thread_manager = ctx.thread_manager.clone();
    let handle = ctx.rt_handle.clone();
    handle.spawn(async move {
        if let Ok(thread) = thread_manager.get_thread(thread_id).await {
            let _ = thread
                .submit(Op::DynamicToolResponse {
                    id: call_id,
                    response,
                })
                .await;
        }
    });
}

fn submit_mcp_server_elicitation_response(
    ctx: &JsonRpcContext,
    thread_id: ThreadId,
    server_name: String,
    request_id: codex_protocol::mcp::RequestId,
    response: v2::McpServerElicitationRequestResponse,
) {
    let thread_manager = ctx.thread_manager.clone();
    let handle = ctx.rt_handle.clone();
    handle.spawn(async move {
        if let Ok(thread) = thread_manager.get_thread(thread_id).await {
            let _ = thread
                .submit(Op::ResolveElicitation {
                    server_name,
                    request_id,
                    decision: response.action.to_core(),
                    content: response.content,
                    meta: response.meta,
                })
                .await;
        }
    });
}

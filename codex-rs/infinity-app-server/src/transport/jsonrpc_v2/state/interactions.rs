//! 宿主待回复交互的有效性与轮次生命周期；不重放命令，也不代替用户作答。

use super::JsonRpcState;
use super::PendingRequest;
use codex_app_server_protocol::RequestId;
use codex_app_server_protocol::ServerNotification;
use codex_app_server_protocol::ServerRequest;
use codex_app_server_protocol::ServerRequestPayload;
use codex_app_server_protocol::ServerRequestResolvedNotification;
use codex_protocol::ThreadId;
use serde::Deserialize;
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InteractionReference {
    pub thread_id: ThreadId,
    pub request_id: RequestId,
}

impl PendingRequest {
    fn interaction_scope(&self) -> Option<(&ThreadId, Option<&str>)> {
        match self {
            Self::CommandApproval {
                thread_id, params, ..
            } => Some((thread_id, Some(&params.turn_id))),
            Self::FileChangeApproval {
                thread_id, params, ..
            } => Some((thread_id, Some(&params.turn_id))),
            Self::ToolUserInput {
                thread_id, params, ..
            } => Some((thread_id, Some(&params.turn_id))),
            Self::McpServerElicitation {
                thread_id, params, ..
            } => Some((thread_id, params.turn_id.as_deref())),
            Self::DynamicToolCall { .. } => None,
        }
    }
}

impl JsonRpcState {
    pub(crate) fn resolve_network_approval(&self, thread_id: ThreadId, approval_id: &str) {
        let resolved = {
            let mut pending = self
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            pending
                .iter()
                .position(|(_, request)| {
                    matches!(
                        request,
                        PendingRequest::CommandApproval {
                            thread_id: owner,
                            params,
                            item_id,
                        } if *owner == thread_id
                            && item_id == approval_id
                            && params.network_approval_context.is_some()
                    )
                })
                .map(|index| pending.remove(index))
        };
        if let Some((request_id, request)) = resolved {
            self.notify_interaction_resolved(&request_id, &request);
        }
    }

    pub(super) fn notify_interaction_resolved(&self, id: &RequestId, request: &PendingRequest) {
        let Some((thread_id, _)) = request.interaction_scope() else {
            return;
        };
        let thread_id = thread_id.to_string();
        self.send_notification_for_thread(
            ServerNotification::ServerRequestResolved(ServerRequestResolvedNotification {
                thread_id: thread_id.clone(),
                request_id: id.clone(),
            }),
            &thread_id,
        );
    }

    pub fn pending_interactions(&self, thread_ids: &[ThreadId]) -> Vec<ServerRequest> {
        let pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pending
            .iter()
            .filter_map(|(id, request)| {
                let (thread_id, _) = request.interaction_scope()?;
                if !thread_ids.contains(thread_id) {
                    return None;
                }
                let payload = match request {
                    PendingRequest::CommandApproval { params, .. } => {
                        ServerRequestPayload::CommandExecutionRequestApproval(*params.clone())
                    }
                    PendingRequest::FileChangeApproval { params, .. } => {
                        ServerRequestPayload::FileChangeRequestApproval(*params.clone())
                    }
                    PendingRequest::ToolUserInput { params, .. } => {
                        ServerRequestPayload::ToolRequestUserInput(*params.clone())
                    }
                    PendingRequest::McpServerElicitation { params, .. } => {
                        ServerRequestPayload::McpServerElicitationRequest(*params.clone())
                    }
                    PendingRequest::DynamicToolCall { .. } => return None,
                };
                Some(payload.request_with_id(id.clone()))
            })
            .collect()
    }

    pub fn resolved_interactions(
        &self,
        requests: Vec<InteractionReference>,
    ) -> Vec<InteractionReference> {
        let pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        requests
            .into_iter()
            .filter(|request| {
                !pending
                    .iter()
                    .find(|(id, _)| id == &request.request_id)
                    .and_then(|(_, pending)| pending.interaction_scope())
                    .is_some_and(|(thread_id, _)| thread_id == &request.thread_id)
            })
            .collect()
    }

    pub(crate) fn resolve_turn_interactions(&self, thread_id: &ThreadId, turn_id: &str) {
        let resolved = {
            let mut pending = self
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut resolved = Vec::new();
            pending.retain(|(id, request)| {
                if request.interaction_scope() == Some((thread_id, Some(turn_id))) {
                    resolved.push(id.clone());
                    false
                } else {
                    true
                }
            });
            resolved
        };
        // 先释放 pending 锁再通知，避免监听器回入状态时死锁。
        let thread_id = thread_id.to_string();
        for request_id in resolved {
            self.send_notification_for_thread(
                ServerNotification::ServerRequestResolved(ServerRequestResolvedNotification {
                    thread_id: thread_id.clone(),
                    request_id,
                }),
                &thread_id,
            );
        }
    }

    pub(crate) fn resolve_mcp_elicitation(
        &self,
        thread_id: &ThreadId,
        server_name: &str,
        core_request_id: &codex_protocol::mcp::RequestId,
    ) {
        let resolved = {
            let mut pending = self
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut resolved = Vec::new();
            pending.retain(|(id, request)| {
                // Core 请求 ID 只在对应 MCP 服务中唯一，不能拿它跨会话清理交互。
                let matches = matches!(request, PendingRequest::McpServerElicitation {
                    thread_id: owner, server_name: server, request_id, ..
                } if owner == thread_id && server == server_name && request_id == core_request_id);
                if matches {
                    resolved.push(id.clone());
                }
                !matches
            });
            resolved
        };
        let thread_id = thread_id.to_string();
        for request_id in resolved {
            self.send_notification_for_thread(
                ServerNotification::ServerRequestResolved(ServerRequestResolvedNotification {
                    thread_id: thread_id.clone(),
                    request_id,
                }),
                &thread_id,
            );
        }
    }
}

#[cfg(test)]
#[path = "interactions_tests.rs"]
mod tests;

use crate::transport::jsonrpc_v2::hub::JsonRpcEventHub;
use codex_app_server_protocol::JSONRPCMessage;
use codex_app_server_protocol::JSONRPCNotification;
use codex_app_server_protocol::JSONRPCRequest;
use codex_app_server_protocol::RequestId;
use codex_app_server_protocol::ServerNotification;
use codex_app_server_protocol::ServerRequest;
use codex_protocol::ThreadId;
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::Mutex;

mod interactions;
pub use interactions::InteractionReference;

#[derive(Debug, Default, Clone)]
pub(crate) struct ConnectionState {
    pub(crate) initialized: bool,
    pub(crate) experimental_api_enabled: bool,
    opted_out_notification_methods: HashSet<String>,
    subscribed_threads: HashSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DynamicToolCallRequest {
    pub(crate) thread_id: ThreadId,
    pub(crate) call_id: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DynamicToolRequestDispatch {
    Delivered,
    NotDelivered(DynamicToolCallRequest),
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct RemovedConnection {
    pub subscribed_threads: HashSet<String>,
    pub(crate) abandoned_dynamic_tool_calls: Vec<DynamicToolCallRequest>,
}

#[derive(Debug)]
pub(crate) enum PendingRequest {
    CommandApproval {
        thread_id: ThreadId,
        params: Box<codex_app_server_protocol::CommandExecutionRequestApprovalParams>,
        item_id: String,
    },
    FileChangeApproval {
        thread_id: ThreadId,
        params: Box<codex_app_server_protocol::FileChangeRequestApprovalParams>,
        item_id: String,
    },
    ToolUserInput {
        thread_id: ThreadId,
        params: Box<codex_app_server_protocol::ToolRequestUserInputParams>,
    },
    DynamicToolCall {
        request: DynamicToolCallRequest,
        recipient_connection_ids: HashSet<u64>,
    },
    McpServerElicitation {
        thread_id: ThreadId,
        params: Box<codex_app_server_protocol::McpServerElicitationRequestParams>,
        server_name: String,
        request_id: codex_protocol::mcp::RequestId,
    },
}

#[derive(Debug, Default)]
struct ThreadEventState {
    last_turn_id: Option<String>,
    file_change_items: HashSet<String>,
    command_execution_items: HashSet<String>,
}

pub enum LoginCancelHandle {
    Browser(codex_login::ShutdownHandle),
    DeviceCode(Arc<tokio::sync::Notify>),
}

impl LoginCancelHandle {
    pub fn shutdown(&self) {
        match self {
            Self::Browser(handle) => handle.shutdown(),
            Self::DeviceCode(cancel) => cancel.notify_waiters(),
        }
    }
}

#[derive(Default)]
pub struct JsonRpcState {
    hub: JsonRpcEventHub,
    // 交互数量有限；顺序存储保证恢复后仍按宿主接收顺序展示。
    pending: Mutex<Vec<(RequestId, PendingRequest)>>,
    thread_state: Mutex<HashMap<String, ThreadEventState>>,
    raw_events_enabled_threads: Mutex<HashSet<String>>,
    connections: Mutex<HashMap<u64, ConnectionState>>,
    active_login_handles: Mutex<HashMap<String, LoginCancelHandle>>,
}

impl JsonRpcState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn hub(&self) -> &JsonRpcEventHub {
        &self.hub
    }

    pub fn next_request_id(&self) -> RequestId {
        // 前端可能跨宿主重启保留旧卡片，不能复用从零开始的编号。
        RequestId::String(uuid::Uuid::new_v4().to_string())
    }

    pub(crate) fn remember_pending(&self, id: RequestId, pending: PendingRequest) {
        let mut guard = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, existing)) = guard.iter_mut().find(|(key, _)| key == &id) {
            *existing = pending;
        } else {
            guard.push((id, pending));
        }
    }

    pub(crate) fn take_pending(
        &self,
        id: &RequestId,
        connection_id: u64,
    ) -> Option<PendingRequest> {
        let mut guard = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(PendingRequest::DynamicToolCall {
            recipient_connection_ids,
            ..
        }) = guard
            .iter()
            .find(|(key, _)| key == id)
            .map(|(_, request)| request)
            && !recipient_connection_ids.contains(&connection_id)
        {
            return None;
        }
        let index = guard.iter().position(|(key, _)| key == id)?;
        let (_, pending) = guard.remove(index);
        drop(guard);
        self.notify_interaction_resolved(id, &pending);
        Some(pending)
    }

    pub(crate) fn dispatch_dynamic_tool_request_for_thread(
        &self,
        id: RequestId,
        request: ServerRequest,
        thread_id: &str,
        pending: DynamicToolCallRequest,
    ) -> DynamicToolRequestDispatch {
        let message = match serde_json::to_value(request)
            .and_then(serde_json::from_value::<JSONRPCRequest>)
        {
            Ok(request) => JSONRPCMessage::Request(request),
            Err(_err) => {
                log::error!("failed to serialize dynamic tool request");
                return DynamicToolRequestDispatch::NotDelivered(pending);
            }
        };
        let connections = self
            .connections
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let recipient_connection_ids = connections
            .iter()
            .filter_map(|(connection_id, state)| {
                state
                    .subscribed_threads
                    .contains(thread_id)
                    .then_some(*connection_id)
            })
            .collect::<HashSet<_>>();
        if recipient_connection_ids.is_empty() {
            return DynamicToolRequestDispatch::NotDelivered(pending);
        }
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((
                id,
                PendingRequest::DynamicToolCall {
                    request: pending,
                    recipient_connection_ids: recipient_connection_ids.clone(),
                },
            ));
        self.hub.emit_message_with_filter(message, |connection_id| {
            recipient_connection_ids.contains(&connection_id)
        });
        DynamicToolRequestDispatch::Delivered
    }

    pub fn update_turn_id(&self, thread_id: &str, turn_id: String) {
        let mut guard = self
            .thread_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = guard.entry(thread_id.to_string()).or_default();
        state.last_turn_id = Some(turn_id);
    }

    pub fn last_turn_id(&self, thread_id: &str) -> Option<String> {
        let guard = self
            .thread_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get(thread_id)
            .and_then(|state| state.last_turn_id.clone())
    }

    pub fn mark_file_change_item(&self, thread_id: &str, item_id: &str) {
        let mut guard = self
            .thread_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = guard.entry(thread_id.to_string()).or_default();
        state.file_change_items.insert(item_id.to_string());
    }

    pub fn is_file_change_item(&self, thread_id: &str, item_id: &str) -> bool {
        let guard = self
            .thread_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get(thread_id)
            .is_some_and(|state| state.file_change_items.contains(item_id))
    }

    pub fn mark_command_execution_item(&self, thread_id: &str, item_id: &str) -> bool {
        let mut guard = self
            .thread_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = guard.entry(thread_id.to_string()).or_default();
        state.command_execution_items.insert(item_id.to_string())
    }

    pub fn unmark_command_execution_item(&self, thread_id: &str, item_id: &str) -> bool {
        let mut guard = self
            .thread_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get_mut(thread_id)
            .is_some_and(|state| state.command_execution_items.remove(item_id))
    }

    pub fn is_command_execution_item(&self, thread_id: &str, item_id: &str) -> bool {
        let guard = self
            .thread_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get(thread_id)
            .is_some_and(|state| state.command_execution_items.contains(item_id))
    }

    pub fn send_notification(&self, notification: ServerNotification) {
        self.send_notification_filtered(notification, |_| true);
    }

    pub fn send_notification_for_thread(&self, notification: ServerNotification, thread_id: &str) {
        let thread_id = thread_id.to_string();
        self.send_notification_filtered(notification, move |state| {
            state.subscribed_threads.contains(thread_id.as_str())
        });
    }

    fn send_notification_filtered<F>(&self, notification: ServerNotification, mut thread_filter: F)
    where
        F: FnMut(&ConnectionState) -> bool,
    {
        let message = match serde_json::to_value(notification)
            .and_then(serde_json::from_value::<JSONRPCNotification>)
        {
            Ok(notification) => JSONRPCMessage::Notification(notification),
            Err(_) => return,
        };
        let notification_method = match &message {
            JSONRPCMessage::Notification(notification) => notification.method.clone(),
            _ => return,
        };
        let opted_out_map = self
            .connections
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        self.hub.emit_message_with_filter(message, |connection_id| {
            opted_out_map.get(&connection_id).is_some_and(|state| {
                !state
                    .opted_out_notification_methods
                    .contains(notification_method.as_str())
                    && thread_filter(state)
            })
        });
    }

    pub fn send_request(&self, request: ServerRequest) {
        self.send_request_filtered(request, |_| true);
    }

    pub fn send_request_for_thread(&self, request: ServerRequest, thread_id: &str) {
        let thread_id = thread_id.to_string();
        self.send_request_filtered(request, move |state| {
            state.subscribed_threads.contains(thread_id.as_str())
        });
    }

    fn send_request_filtered<F>(&self, request: ServerRequest, mut thread_filter: F)
    where
        F: FnMut(&ConnectionState) -> bool,
    {
        let message = match serde_json::to_value(request)
            .and_then(serde_json::from_value::<JSONRPCRequest>)
        {
            Ok(request) => JSONRPCMessage::Request(request),
            Err(_) => return,
        };
        let connection_map = self
            .connections
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        self.hub.emit_message_with_filter(message, |connection_id| {
            connection_map
                .get(&connection_id)
                .is_some_and(&mut thread_filter)
        });
    }

    pub fn initialize_connection(
        &self,
        connection_id: u64,
        experimental_api_enabled: bool,
        opted_out_notification_methods: HashSet<String>,
    ) -> Result<(), codex_app_server_protocol::JSONRPCErrorError> {
        let mut guard = self
            .connections
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard
            .get(&connection_id)
            .is_some_and(|state| state.initialized)
        {
            return Err(codex_app_server_protocol::JSONRPCErrorError {
                code: super::INVALID_REQUEST_ERROR_CODE,
                message: "Already initialized".into(),
                data: None,
            });
        }
        guard.insert(
            connection_id,
            ConnectionState {
                initialized: true,
                experimental_api_enabled,
                opted_out_notification_methods,
                subscribed_threads: HashSet::new(),
            },
        );
        Ok(())
    }

    pub(crate) fn connection_state(&self, connection_id: u64) -> ConnectionState {
        let guard = self
            .connections
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(&connection_id).cloned().unwrap_or_default()
    }

    pub fn connection_subscribed_to(&self, connection_id: u64, thread_id: &str) -> bool {
        self.connection_state(connection_id)
            .subscribed_threads
            .contains(thread_id)
    }

    pub fn remove_connection(&self, connection_id: u64) -> RemovedConnection {
        let mut connections = self
            .connections
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let subscribed_threads = connections
            .remove(&connection_id)
            .map(|state| state.subscribed_threads)
            .unwrap_or_default();
        let mut abandoned_dynamic_tool_calls = Vec::new();
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain_mut(|(_, pending)| match pending {
                PendingRequest::DynamicToolCall {
                    request,
                    recipient_connection_ids,
                } => {
                    recipient_connection_ids.remove(&connection_id);
                    if recipient_connection_ids.is_empty() {
                        abandoned_dynamic_tool_calls.push(request.clone());
                        false
                    } else {
                        true
                    }
                }
                _ => true,
            });
        RemovedConnection {
            subscribed_threads,
            abandoned_dynamic_tool_calls,
        }
    }

    pub fn ensure_connection_thread_subscription(&self, connection_id: u64, thread_id: &str) {
        let mut guard = self
            .connections
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = guard.entry(connection_id).or_default();
        state.subscribed_threads.insert(thread_id.to_string());
    }

    pub fn remove_connection_thread_subscription(
        &self,
        connection_id: u64,
        thread_id: &str,
    ) -> bool {
        let mut guard = self
            .connections
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = guard.entry(connection_id).or_default();
        state.subscribed_threads.remove(thread_id)
    }

    pub fn remove_thread_runtime_state(&self, thread_id: &str) {
        {
            let mut guard = self
                .thread_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.remove(thread_id);
        }
        {
            let mut guard = self
                .raw_events_enabled_threads
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.remove(thread_id);
        }
        {
            let mut guard = self
                .connections
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for state in guard.values_mut() {
                state.subscribed_threads.remove(thread_id);
            }
        }
    }

    pub fn set_thread_raw_events_enabled(&self, thread_id: &str, enabled: bool) {
        let mut guard = self
            .raw_events_enabled_threads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if enabled {
            guard.insert(thread_id.to_string());
        } else {
            guard.remove(thread_id);
        }
    }

    pub fn is_thread_raw_events_enabled(&self, thread_id: &str) -> bool {
        let guard = self
            .raw_events_enabled_threads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.contains(thread_id)
    }

    pub fn replace_login_handle(&self, login_id: String, handle: LoginCancelHandle) {
        let mut guard = self
            .active_login_handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (_, existing_handle) in guard.drain() {
            existing_handle.shutdown();
        }
        guard.insert(login_id, handle);
    }

    pub fn cancel_login_handles(&self) {
        let mut guard = self
            .active_login_handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (_, handle) in guard.drain() {
            handle.shutdown();
        }
    }

    pub fn take_login_handle(&self, login_id: &str) -> Option<LoginCancelHandle> {
        let mut guard = self
            .active_login_handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(login_id)
    }
}

#[cfg(test)]
mod tests {
    use super::DynamicToolCallRequest;
    use super::DynamicToolRequestDispatch;
    use super::JsonRpcState;
    use codex_app_server_protocol::DynamicToolCallParams;
    use codex_app_server_protocol::RequestId;
    use codex_app_server_protocol::ServerRequest;
    use codex_app_server_protocol::ServerRequestPayload;
    use codex_protocol::ThreadId;
    use pretty_assertions::assert_eq;
    use std::collections::HashSet;

    fn dynamic_tool_request(
        request_id: RequestId,
        thread_id: ThreadId,
        call_id: &str,
    ) -> ServerRequest {
        ServerRequestPayload::DynamicToolCall(DynamicToolCallParams {
            thread_id: thread_id.to_string(),
            turn_id: "turn-1".to_string(),
            call_id: call_id.to_string(),
            namespace: Some("app_plugin".to_string()),
            tool: "run".to_string(),
            arguments: serde_json::json!({}),
        })
        .request_with_id(request_id)
    }

    #[test]
    fn dynamic_tool_response_is_limited_to_recipient_connections() {
        let state = JsonRpcState::new();
        let thread_id = ThreadId::new();
        let thread_id_string = thread_id.to_string();
        let request_id = RequestId::Integer(7);
        state
            .initialize_connection(11, false, HashSet::new())
            .unwrap();
        state.ensure_connection_thread_subscription(11, &thread_id_string);

        let pending = DynamicToolCallRequest {
            thread_id,
            call_id: "call-1".to_string(),
        };
        assert_eq!(
            state.dispatch_dynamic_tool_request_for_thread(
                request_id.clone(),
                dynamic_tool_request(request_id.clone(), thread_id, "call-1"),
                &thread_id_string,
                pending.clone(),
            ),
            DynamicToolRequestDispatch::Delivered,
        );

        assert!(state.take_pending(&request_id, 12).is_none());
        assert!(matches!(
            state.take_pending(&request_id, 11),
            Some(super::PendingRequest::DynamicToolCall { request, .. }) if request == pending
        ));
    }

    #[test]
    fn dynamic_tool_call_is_abandoned_after_last_recipient_disconnects() {
        let state = JsonRpcState::new();
        let thread_id = ThreadId::new();
        let thread_id_string = thread_id.to_string();
        let request_id = RequestId::Integer(8);
        for connection_id in [21, 22] {
            state
                .initialize_connection(connection_id, false, HashSet::new())
                .unwrap();
            state.ensure_connection_thread_subscription(connection_id, &thread_id_string);
        }
        let pending = DynamicToolCallRequest {
            thread_id,
            call_id: "call-2".to_string(),
        };
        assert_eq!(
            state.dispatch_dynamic_tool_request_for_thread(
                request_id.clone(),
                dynamic_tool_request(request_id, thread_id, "call-2"),
                &thread_id_string,
                pending.clone(),
            ),
            DynamicToolRequestDispatch::Delivered,
        );

        assert_eq!(
            state.remove_connection(21).abandoned_dynamic_tool_calls,
            Vec::new(),
        );
        assert_eq!(
            state.remove_connection(22).abandoned_dynamic_tool_calls,
            vec![pending],
        );
    }

    #[test]
    fn dynamic_tool_call_without_recipient_is_not_stored() {
        let state = JsonRpcState::new();
        let thread_id = ThreadId::new();
        let request_id = RequestId::Integer(9);
        let pending = DynamicToolCallRequest {
            thread_id,
            call_id: "call-3".to_string(),
        };

        assert_eq!(
            state.dispatch_dynamic_tool_request_for_thread(
                request_id.clone(),
                dynamic_tool_request(request_id.clone(), thread_id, "call-3"),
                &thread_id.to_string(),
                pending.clone(),
            ),
            DynamicToolRequestDispatch::NotDelivered(pending),
        );
        assert!(state.take_pending(&request_id, 0).is_none());
    }
}

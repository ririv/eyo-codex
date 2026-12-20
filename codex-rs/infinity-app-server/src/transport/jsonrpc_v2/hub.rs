use codex_app_server_protocol::JSONRPCMessage;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

pub trait JsonRpcEventListener: Send + Sync {
    fn on_event(&self, message: String);
}

pub struct JsonRpcEventHub {
    listeners: Mutex<Vec<(u64, Arc<dyn JsonRpcEventListener>)>>,
    next_id: AtomicU64,
}

impl Default for JsonRpcEventHub {
    fn default() -> Self {
        Self::new()
    }
}

impl JsonRpcEventHub {
    pub fn new() -> Self {
        Self {
            listeners: Mutex::new(Vec::new()),
            next_id: AtomicU64::new(1),
        }
    }

    pub fn add_listener_with_id(&self, listener: Arc<dyn JsonRpcEventListener>) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.set_listener_for_connection(id, listener);
        id
    }

    pub fn set_listener_for_connection(
        &self,
        connection_id: u64,
        listener: Arc<dyn JsonRpcEventListener>,
    ) {
        let mut guard = self
            .listeners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|(listener_id, _)| *listener_id != connection_id);
        guard.push((connection_id, listener));
    }

    pub fn remove_listener(&self, id: u64) {
        let mut guard = self
            .listeners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|(listener_id, _)| *listener_id != id);
    }

    pub fn emit_message(&self, message: JSONRPCMessage) {
        self.emit_message_with_filter(message, |_| true);
    }

    pub fn emit_message_with_filter<F>(&self, message: JSONRPCMessage, mut filter: F)
    where
        F: FnMut(u64) -> bool,
    {
        let payload = match serde_json::to_string(&message) {
            Ok(payload) => payload,
            Err(_) => return,
        };
        #[cfg(debug_assertions)]
        if serde_json::from_str::<JSONRPCMessage>(&payload).is_err() {
            log::warn!("jsonrpc hub: dropped invalid jsonrpc payload");
            return;
        }
        let listeners = {
            let guard = self
                .listeners
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.clone()
        };
        for (id, listener) in listeners {
            if !filter(id) {
                continue;
            }
            listener.on_event(payload.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codex_app_server_protocol::JSONRPCNotification;

    #[derive(Default)]
    struct RecordingListener {
        messages: Mutex<Vec<String>>,
    }

    impl JsonRpcEventListener for RecordingListener {
        fn on_event(&self, message: String) {
            self.messages
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(message);
        }
    }

    #[test]
    fn explicit_connection_listener_receives_filtered_event() {
        let hub = JsonRpcEventHub::new();
        let uniffi_listener = Arc::new(RecordingListener::default());
        let websocket_listener = Arc::new(RecordingListener::default());
        hub.set_listener_for_connection(0, uniffi_listener.clone());
        let websocket_connection_id = hub.add_listener_with_id(websocket_listener.clone());

        hub.emit_message_with_filter(notification("turn/completed"), |connection_id| {
            connection_id == 0
        });

        assert_eq!(message_count(&uniffi_listener), 1);
        assert_eq!(message_count(&websocket_listener), 0);
        assert_ne!(websocket_connection_id, 0);
    }

    #[test]
    fn setting_same_connection_listener_replaces_previous_listener() {
        let hub = JsonRpcEventHub::new();
        let previous = Arc::new(RecordingListener::default());
        let current = Arc::new(RecordingListener::default());
        hub.set_listener_for_connection(0, previous.clone());
        hub.set_listener_for_connection(0, current.clone());

        hub.emit_message(notification("turn/completed"));

        assert_eq!(message_count(&previous), 0);
        assert_eq!(message_count(&current), 1);
    }

    fn notification(method: &str) -> JSONRPCMessage {
        JSONRPCMessage::Notification(JSONRPCNotification {
            method: method.to_string(),
            params: None,
        })
    }

    fn message_count(listener: &RecordingListener) -> usize {
        listener
            .messages
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }
}

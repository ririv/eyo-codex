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

    pub(crate) fn emit_payload_for_connection(&self, payload: String, connection: u64) -> bool {
        let listener = self
            .listeners
            .lock()
            .unwrap()
            .iter()
            .find(|(id, _)| *id == connection)
            .map(|(_, listener)| listener.clone());
        if let Some(listener) = listener {
            listener.on_event(payload);
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

        hub.emit_payload_for_connection("turn/completed".into(), 0);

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

        hub.emit_payload_for_connection("turn/completed".into(), 0);

        assert_eq!(message_count(&previous), 0);
        assert_eq!(message_count(&current), 1);
    }

    fn message_count(listener: &RecordingListener) -> usize {
        listener
            .messages
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }
}

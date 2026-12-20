//! Publishes thread-scoped invalidations without exposing form contents in notifications.

use super::JsonRpcState;
use super::UNIFFI_CONNECTION_ID;
use codex_protocol::ThreadId;
use serde_json::json;

pub(super) fn changed(state: &JsonRpcState, thread: ThreadId) {
    state.hub().emit_payload_for_connection(
        json!({"jsonrpc": "2.0", "method": "host/interaction/changed", "params": {"threadId": thread}})
            .to_string(),
        UNIFFI_CONNECTION_ID,
    );
}

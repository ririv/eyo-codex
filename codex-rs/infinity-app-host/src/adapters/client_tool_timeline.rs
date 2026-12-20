//! Publishes client tool items through the host's existing timeline and rollout.

use std::time::Duration;

use codex_app_server_protocol::{
    ItemCompletedNotification, ItemStartedNotification, ServerNotification,
};
use codex_core::CodexThread;
use codex_extension_api::ToolCall;
use codex_history::RolloutItem;
use codex_protocol::ThreadId;
use codex_protocol::dynamic_tools::DynamicToolResponse;
use codex_protocol::items::{DynamicToolCallItem, DynamicToolCallStatus, TurnItem};
use codex_protocol::protocol::{EventMsg, ItemCompletedEvent, ItemStartedEvent};
use codex_thread_store::{ThreadStoreError, ThreadStoreResult};
use serde_json::Value;

use crate::transport::jsonrpc_v2::JsonRpcState;
use crate::transport::jsonrpc_v2::timeline_presentation;

pub(crate) struct ToolTimeline<'a> {
    state: &'a JsonRpcState,
    thread: &'a CodexThread,
    thread_id: ThreadId,
    turn_id: String,
    item: DynamicToolCallItem,
    started_at_ms: i64,
    ephemeral: bool,
}

impl<'a> ToolTimeline<'a> {
    pub(crate) async fn start(
        state: &'a JsonRpcState,
        thread: &'a CodexThread,
        thread_id: ThreadId,
        call: &ToolCall<'_>,
        arguments: Value,
    ) -> ThreadStoreResult<Self> {
        let timeline = Self {
            state,
            thread,
            thread_id,
            turn_id: call.turn_id.clone(),
            item: DynamicToolCallItem {
                id: call.call_id.clone(),
                namespace: call.tool_name.namespace.clone(),
                tool: call.tool_name.name.clone(),
                arguments,
                status: DynamicToolCallStatus::InProgress,
                content_items: None,
                success: None,
                error: None,
                duration: None,
            },
            started_at_ms: timestamp_ms(),
            ephemeral: call.ephemeral,
        };
        let item = TurnItem::DynamicToolCall(timeline.item.clone());
        timeline
            .record(EventMsg::ItemStarted(ItemStartedEvent {
                thread_id,
                turn_id: timeline.turn_id.clone(),
                item: item.clone(),
                started_at_ms: timeline.started_at_ms,
            }))
            .await?;
        timeline.publish(ServerNotification::ItemStarted(
            ItemStartedNotification::new(
                thread_id.to_string(),
                timeline.turn_id.clone(),
                item.into(),
                timeline.started_at_ms,
            ),
        ))?;
        Ok(timeline)
    }

    pub(crate) async fn finish(
        mut self,
        response: &DynamicToolResponse,
        duration: Duration,
    ) -> ThreadStoreResult<()> {
        self.item.status = if response.success {
            DynamicToolCallStatus::Completed
        } else {
            DynamicToolCallStatus::Failed
        };
        self.item.success = Some(response.success);
        self.item.content_items = Some(response.content_items.clone());
        self.item.duration = Some(duration);
        let item = TurnItem::DynamicToolCall(self.item.clone());
        let completed_at_ms = timestamp_ms();
        self.record(EventMsg::ItemCompleted(ItemCompletedEvent {
            thread_id: self.thread_id,
            turn_id: self.turn_id.clone(),
            item: item.clone(),
            content_token_count: None,
            started_at_ms: Some(self.started_at_ms),
            completed_at_ms,
        }))
        .await?;
        self.publish(ServerNotification::ItemCompleted(
            ItemCompletedNotification::new(
                self.thread_id.to_string(),
                self.turn_id.clone(),
                item.into(),
                Some(self.started_at_ms),
                completed_at_ms,
            ),
        ))?;
        Ok(())
    }

    async fn record(&self, event: EventMsg) -> ThreadStoreResult<()> {
        if self.ephemeral {
            return Ok(());
        }
        // 写入标准会话条目，不重发工具请求，也不另外保存一份历史。
        self.thread
            .append_rollout_items(&[RolloutItem::EventMsg(event)])
            .await
    }

    fn publish(&self, event: ServerNotification) -> ThreadStoreResult<()> {
        let method = event.to_string();
        let params = event
            .to_params()
            .map_err(|error| ThreadStoreError::Internal {
                message: error.to_string(),
            })?;
        let mut payload = serde_json::json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        timeline_presentation::project_event(&mut payload);
        self.state
            .emit_to_thread_subscribers(&self.thread_id.to_string(), payload.to_string());
        Ok(())
    }
}

fn timestamp_ms() -> i64 {
    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
}

mod history;

use std::sync::{Arc, Weak};
use std::time::Instant;

use codex_app_server_protocol::{JSONRPCMessage, JSONRPCRequest, RequestId, ThreadResumeParams};
use codex_extension_api::{ExtensionFuture, ToolCall};
use codex_protocol::ThreadId;
use codex_protocol::dynamic_tools::{DynamicToolCallOutputContentItem, DynamicToolResponse};
use codex_thread_store::ThreadStore;
use infinity_agent_tools::ConversationHost;
use serde_json::Value;

use crate::adapters::client_tool_timeline::ToolTimeline;
use crate::transport::jsonrpc_v2::JsonRpcState;

/// 在发起方已订阅的 app-server 连接上恢复尚未加载的目标。
pub(super) struct ConversationRelayHost(Weak<JsonRpcState>);

impl ConversationRelayHost {
    pub(super) fn new(state: &Arc<JsonRpcState>) -> Self {
        Self(Arc::downgrade(state))
    }
}

impl ConversationHost for ConversationRelayHost {
    fn track_call<'a>(
        &'a self,
        source: ThreadId,
        call: &'a ToolCall<'_>,
        arguments: Value,
        execute: ExtensionFuture<'a, Result<Value, String>>,
    ) -> ExtensionFuture<'a, Result<Value, String>> {
        Box::pin(async move {
            let state = self.0.upgrade().ok_or("会话宿主已关闭。")?;
            let manager = state
                .execution_thread_manager
                .get()
                .and_then(Weak::upgrade)
                .ok_or("会话运行时未就绪。")?;
            let thread = manager
                .get_thread(source)
                .await
                .map_err(|_| "发起会话已关闭。")?;
            let start = Instant::now();
            let timeline = ToolTimeline::start(&state, &thread, source, call, arguments)
                .await
                .map_err(|err| format!("无法记录询问开始；消息没有发送：{err}"))?;
            let result = execute.await;
            let response = DynamicToolResponse {
                success: result.is_ok(),
                content_items: vec![DynamicToolCallOutputContentItem::InputText {
                    text: match &result {
                        Ok(value) => value.to_string(),
                        Err(error) => error.clone(),
                    },
                }],
            };
            timeline
                .finish(&response, start.elapsed())
                .await
                .map_err(|err| format!("无法记录询问结果；请勿自动重新发送：{err}"))?;
            result
        })
    }

    fn resume(
        &self,
        source: ThreadId,
        target: ThreadId,
    ) -> ExtensionFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let state = self.0.upgrade().ok_or("会话宿主已关闭。")?;
            let connection = state
                .subscribed_connection(&source.to_string())
                .ok_or("发起会话已没有活动的宿主连接。")?;
            let target = target.to_string();
            let params = ThreadResumeParams {
                thread_id: target.clone(),
                exclude_turns: true,
                ..Default::default()
            };
            let response = state
                .upstream
                .request(
                    connection,
                    JSONRPCRequest {
                        id: RequestId::String(format!(
                            "conversation-resume/{}",
                            uuid::Uuid::now_v7()
                        )),
                        method: "thread/resume".to_owned(),
                        params: Some(serde_json::to_value(params).map_err(|err| err.to_string())?),
                        trace: None,
                    },
                )
                .await;
            match response {
                JSONRPCMessage::Response(response) => {
                    if response
                        .result
                        .pointer("/thread/id")
                        .and_then(|id| id.as_str())
                        != Some(target.as_str())
                    {
                        return Err("恢复后的会话与目标不一致。".to_owned());
                    }
                    Ok(())
                }
                JSONRPCMessage::Error(error) => {
                    Err(format!("无法恢复目标会话：{}", error.error.message))
                }
                _ => Err("恢复目标会话时收到无效回执。".to_owned()),
            }
        })
    }

    fn wait_for_reply<'a>(
        &'a self,
        store: &'a dyn ThreadStore,
        target: ThreadId,
        turn_id: &'a str,
    ) -> ExtensionFuture<'a, Result<String, String>> {
        Box::pin(history::wait_for_reply(store, target, turn_id))
    }
}

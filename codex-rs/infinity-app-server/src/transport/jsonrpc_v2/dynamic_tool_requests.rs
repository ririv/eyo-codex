use super::state::DynamicToolCallRequest;
use codex_core::ThreadManager;
use codex_protocol::dynamic_tools::DynamicToolCallOutputContentItem;
use codex_protocol::dynamic_tools::DynamicToolResponse;
use codex_protocol::protocol::Op;
use std::sync::Arc;
use tokio::runtime::Handle;

#[derive(Debug)]
pub(crate) enum DynamicToolCallFailure {
    NoRecipient,
    ClientDisconnected,
}

impl DynamicToolCallFailure {
    fn message(&self) -> &'static str {
        match self {
            Self::NoRecipient => "没有客户端可以处理动态工具调用",
            Self::ClientDisconnected => "客户端已断开，动态工具调用已取消",
        }
    }
}

pub(crate) fn submit_dynamic_tool_call_failure(
    thread_manager: Arc<ThreadManager>,
    rt_handle: Handle,
    request: DynamicToolCallRequest,
    failure: DynamicToolCallFailure,
) {
    rt_handle.spawn(async move {
        log::warn!(
            "dynamic tool call unavailable thread={} call_id={} reason={failure:?}",
            request.thread_id,
            request.call_id
        );
        let Ok(thread) = thread_manager.get_thread(request.thread_id).await else {
            log::warn!(
                "dynamic tool failure response skipped: thread not found thread={} call_id={}",
                request.thread_id,
                request.call_id
            );
            return;
        };
        let call_id = request.call_id;
        if thread
            .submit(Op::DynamicToolResponse {
                id: call_id.clone(),
                response: DynamicToolResponse {
                    content_items: vec![DynamicToolCallOutputContentItem::InputText {
                        text: failure.message().to_string(),
                    }],
                    success: false,
                },
            })
            .await
            .is_err()
        {
            log::warn!(
                "dynamic tool failure response rejected thread={} call_id={call_id}",
                request.thread_id
            );
        }
    });
}

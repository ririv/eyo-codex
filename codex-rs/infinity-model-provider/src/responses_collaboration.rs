//! DeepSeek 官方 Responses 端点的 V2 协作消息适配，仅用于模型收发边界。

use crate::collaboration::{attributed_agent_text, carries_agent_message};
use codex_model_provider_info::{ModelProviderInfo, WireApi};
use codex_protocol::error::CodexErr;
use codex_protocol::models::{ContentItem, ResponseItem};

#[cfg(test)]
#[path = "responses_collaboration_tests.rs"]
mod tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollaborationWire {
    Native,
    AttributedText,
}

// DeepSeek 会静默忽略 agent_message：
// https://github.com/deepseek-ai/awesome-deepseek-agent/issues/392
// https://github.com/openai/codex/issues/33551
// 上游修复后先用 Native 验证新任务、追问和回传；这是唯一的回退开关。
const DEEPSEEK_RESPONSES: CollaborationWire = CollaborationWire::AttributedText;

impl CollaborationWire {
    pub fn for_provider(provider: &ModelProviderInfo) -> Self {
        match (
            provider.wire_api,
            provider
                .base_url
                .as_deref()
                .map(|url| url.trim_end_matches('/')),
        ) {
            (
                WireApi::Responses,
                Some("https://api.deepseek.com" | "https://api.deepseek.com/v1"),
            ) => DEEPSEEK_RESPONSES,
            _ => Self::Native,
        }
    }

    pub fn prepare_input(self, items: &mut [ResponseItem]) -> Result<(), CodexErr> {
        if self == Self::Native {
            return Ok(());
        }
        for item in items {
            let ResponseItem::AgentMessage {
                author,
                recipient,
                content,
                ..
            } = item
            else {
                continue;
            };
            let text = attributed_agent_text(author, recipient, content).ok_or_else(|| {
                CodexErr::InvalidRequest(
                    "DeepSeek 协作消息需要明文任务，无法转发加密或空消息".into(),
                )
            })?;
            // 只改请求副本。使用普通输入权限，显式说明消息来源，不冒充系统指令。
            *item = ResponseItem::Message {
                id: None,
                encrypted_content: None,
                status: None,
                role: "user".into(),
                content: vec![ContentItem::InputText { text }],
                phase: None,
                internal_chat_message_metadata_passthrough: None,
            };
        }
        Ok(())
    }

    pub fn normalize_completed(self, item: &mut ResponseItem) {
        if self == Self::AttributedText
            && let ResponseItem::FunctionCall {
                namespace,
                name,
                encrypted_function_args,
                ..
            } = item
            && carries_agent_message(namespace.as_deref(), name)
            && encrypted_function_args.is_none()
        {
            // 官方端点按普通函数参数返回明文；保留服务端显式给出的加密标记。
            *encrypted_function_args = Some(Vec::new());
        }
    }
}

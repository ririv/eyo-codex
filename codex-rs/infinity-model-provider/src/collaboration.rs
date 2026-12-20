use codex_protocol::models::{AgentMessageInputContent, plaintext_agent_message_content};

pub(crate) fn carries_agent_message(namespace: Option<&str>, name: &str) -> bool {
    namespace == Some("collaboration")
        && matches!(name, "spawn_agent" | "followup_task" | "send_message")
}

pub(crate) fn attributed_agent_text(
    author: &str,
    recipient: &str,
    content: &[AgentMessageInputContent],
) -> Option<String> {
    plaintext_agent_message_content(content)
        .map(|text| format!("Inter-agent message ({author} → {recipient}):\n{text}"))
}

use super::*;
use serde_json::{Value, json};

fn item(value: Value) -> ResponseItem {
    serde_json::from_value(value).unwrap()
}

#[test]
fn only_official_responses_uses_the_configured_policy() {
    for (url, wire, expected) in [
        (
            "https://api.deepseek.com/",
            WireApi::Responses,
            DEEPSEEK_RESPONSES,
        ),
        (
            "https://api.deepseek.com/v1",
            WireApi::Responses,
            DEEPSEEK_RESPONSES,
        ),
        (
            "https://api.deepseek.com/anthropic",
            WireApi::AnthropicMessages,
            CollaborationWire::Native,
        ),
        (
            "https://api.openai.com/v1",
            WireApi::Responses,
            CollaborationWire::Native,
        ),
        (
            "https://api.deepseek.com.example.org",
            WireApi::Responses,
            CollaborationWire::Native,
        ),
    ] {
        let provider = ModelProviderInfo {
            base_url: Some(url.into()),
            wire_api: wire,
            ..Default::default()
        };
        assert_eq!(CollaborationWire::for_provider(&provider), expected);
    }
}

#[test]
fn new_tasks_followups_and_replies_are_attributed_without_changing_history() {
    for (from, to, text) in [
        ("/root", "/root/child", "NEW_TASK: 计算 37 × 14"),
        ("/root", "/root/child", "MESSAGE: 再算一次"),
        ("/root/child", "/root", "FINAL_ANSWER: 518"),
    ] {
        let original = item(
            json!({"type":"agent_message","author":from,"recipient":to,"content":[{"type":"input_text","text":text}]}),
        );
        let ordinary = item(
            json!({"type":"message","role":"user","content":[{"type":"input_text","text":"普通输入"}]}),
        );
        let mut input = [ordinary.clone(), original.clone()];
        CollaborationWire::Native.prepare_input(&mut input).unwrap();
        assert_eq!(input[1], original);
        CollaborationWire::AttributedText
            .prepare_input(&mut input)
            .unwrap();
        assert_eq!(input[0], ordinary);
        assert_eq!(
            input[1],
            item(
                json!({"type":"message","role":"user","content":[{"type":"input_text","text":format!("Inter-agent message ({from} → {to}):\n{text}")}]})
            )
        );
    }
}

#[test]
fn encrypted_payload_is_not_forwarded_as_plaintext() {
    let mut input = [item(
        json!({"type":"agent_message","author":"/root","recipient":"/root/child","content":[{"type":"input_text","text":"Payload:"},{"type":"encrypted_content","encrypted_content":"opaque"}]}),
    )];
    assert!(
        CollaborationWire::AttributedText
            .prepare_input(&mut input)
            .is_err()
    );
}

#[test]
fn only_plaintext_collaboration_calls_receive_the_marker() {
    for (name, namespace, marker, policy, expected) in [
        (
            "spawn_agent",
            "collaboration",
            None,
            CollaborationWire::AttributedText,
            Some(vec![]),
        ),
        (
            "send_message",
            "collaboration",
            None,
            CollaborationWire::AttributedText,
            Some(vec![]),
        ),
        (
            "followup_task",
            "collaboration",
            None,
            CollaborationWire::AttributedText,
            Some(vec![]),
        ),
        (
            "spawn_agent",
            "collaboration",
            Some(vec!["message"]),
            CollaborationWire::AttributedText,
            Some(vec!["message"]),
        ),
        (
            "spawn_agent",
            "custom",
            None,
            CollaborationWire::AttributedText,
            None,
        ),
        (
            "wait_agent",
            "collaboration",
            None,
            CollaborationWire::AttributedText,
            None,
        ),
        (
            "spawn_agent",
            "collaboration",
            None,
            CollaborationWire::Native,
            None,
        ),
    ] {
        let mut raw = json!({"type":"function_call","call_id":"call_1","name":name,"namespace":namespace,"arguments":"{}"});
        if let Some(marker) = marker {
            raw["encrypted_function_args"] = json!(marker);
        }
        let mut call = item(raw.clone());
        policy.normalize_completed(&mut call);
        if let Some(marker) = expected {
            raw["encrypted_function_args"] = json!(marker);
        }
        assert_eq!(call, item(raw));
    }
}

use super::*;
use codex_history::CompactedItem;
use codex_protocol::ResponseItemId;
use codex_protocol::models::{ContentItem, ReasoningItemContent};
use codex_protocol::protocol::{SessionMeta, SessionMetaLine};

fn provider_header(owner: ThreadId, provider: &str) -> RolloutItem {
    RolloutItem::SessionMeta(Box::new(SessionMetaLine {
        meta: SessionMeta {
            id: owner,
            session_id: owner.into(),
            model_provider: Some(provider.into()),
            ..Default::default()
        },
        git: None,
    }))
}

fn private_reasoning(value: &str) -> RolloutItem {
    RolloutItem::ResponseItem(ResponseItemEnvelope::new(ResponseItem::Reasoning {
        id: None,
        summary: Vec::new(),
        content: None,
        encrypted_content: Some(value.into()),
        internal_chat_message_metadata_passthrough: None,
    }))
}

#[test]
fn provider_segments_keep_current_context_and_ignore_foreign_headers() {
    let owner = ThreadId::new();
    let history = vec![
        provider_header(owner, "one"),
        private_reasoning("foreign-one"),
        provider_header(ThreadId::new(), "two"),
        private_reasoning("still-foreign"),
        provider_header(owner, "two"),
        private_reasoning("current-two"),
    ];
    let source = serde_json::to_value(&history).unwrap();
    let prepared = prepare_provider_segments(history.clone(), Some(owner), "two");
    let reasoning = prepared
        .iter()
        .filter_map(|item| match item {
            RolloutItem::ResponseItem(response) => match &response.item {
                ResponseItem::Reasoning {
                    encrypted_content, ..
                } => encrypted_content.as_deref(),
                _ => None,
            },
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(reasoning, vec!["current-two"]);
    assert_eq!(serde_json::to_value(history).unwrap(), source);
}

#[test]
fn unattributed_import_is_not_assigned_to_a_provider() {
    let history = vec![private_reasoning("caller-owned")];
    let prepared = prepare_provider_segments(history.clone(), None, "two");
    assert_eq!(
        serde_json::to_value(prepared).unwrap(),
        serde_json::to_value(history).unwrap()
    );
}

#[test]
fn provider_adapter_preserves_same_provider_and_does_not_mutate_source() {
    let items = vec![RolloutItem::ResponseItem(ResponseItemEnvelope::new(
        ResponseItem::Reasoning {
            id: None,
            summary: Vec::new(),
            content: None,
            encrypted_content: Some("opaque".into()),
            internal_chat_message_metadata_passthrough: None,
        },
    ))];
    let source = items;
    let same = ProviderHistory::new("one", "one").prepare_items(source.clone());
    assert_eq!(
        serde_json::to_value(&same).unwrap(),
        serde_json::to_value(&source).unwrap(),
    );
    let cross = ProviderHistory::new("one", "two").prepare_items(source.clone());
    assert!(cross.is_empty());
    assert_eq!(source.len(), 1);
}
#[test]
fn cross_provider_history_removes_provider_bound_items_and_output_ids() {
    let message = ResponseItemEnvelope::new(ResponseItem::Message {
        id: Some(ResponseItemId::from_server(
            "a4587615-3e5d-45b1-90cd-944cd8f94ae9".to_string(),
        )),
        role: "assistant".to_string(),
        content: vec![ContentItem::OutputText {
            text: "保留的回复".to_string(),
            annotations: None,
            logprobs: None,
        }],
        encrypted_content: None,
        status: None,
        phase: None,
        internal_chat_message_metadata_passthrough: None,
    });
    let reasoning = ResponseItemEnvelope::new(ResponseItem::Reasoning {
        id: None,
        summary: Vec::new(),
        content: Some(vec![ReasoningItemContent::ReasoningText {
            text: "提供商私有推理".to_string(),
        }]),
        encrypted_content: Some("opaque".to_string()),
        internal_chat_message_metadata_passthrough: None,
    });
    let history = vec![
        RolloutItem::ResponseItem(reasoning.clone()),
        RolloutItem::ResponseItem(message.clone()),
        RolloutItem::Compacted(Box::new(CompactedItem {
            message: String::new(),
            replacement_history: Some(vec![reasoning, message]),
            guardian_history: None,
            retained_context: None,
            mcp_resource_origins: None,
            window_number: None,
            first_window_id: None,
            previous_window_id: None,
            window_id: None,
            compaction_response_id: None,
            latest_token_usage_record: None,
            resume_metadata: None,
        })),
    ];

    let prepared = prepare_items(history);

    assert!(matches!(
        prepared.first(),
        Some(RolloutItem::ResponseItem(response)) if response.item.id().is_none()
    ));
    let replacement_history = prepared.iter().find_map(|item| match item {
        RolloutItem::Compacted(compacted) => compacted.replacement_history.as_ref(),
        _ => None,
    });
    assert_eq!(replacement_history.map(Vec::len), Some(1));
    assert!(
        replacement_history
            .and_then(|history| history.first())
            .is_some_and(|response| response.item.id().is_none())
    );
}

#[test]
fn cross_provider_history_preserves_function_call_content_but_clears_output_id() {
    let history = vec![RolloutItem::ResponseItem(ResponseItemEnvelope::new(
        ResponseItem::FunctionCall {
            id: Some(ResponseItemId::from_server(
                "a4587615-3e5d-45b1-90cd-944cd8f94ae9".to_string(),
            )),
            name: "weather".to_string(),
            namespace: None,
            arguments: r#"{"city":"上海"}"#.to_string(),
            encrypted_function_args: None,
            encrypted_content: None,
            status: None,
            call_id: "call_foreign".to_string(),
            internal_chat_message_metadata_passthrough: None,
        },
    ))];

    let prepared = prepare_items(history);

    assert!(matches!(
        prepared.as_slice(),
        [RolloutItem::ResponseItem(response)]
            if matches!(
                &response.item,
                ResponseItem::FunctionCall {
                    id: None,
                    name,
                    arguments,
                    call_id,
                    ..
                } if name == "weather"
                    && arguments == r#"{"city":"上海"}"#
                    && call_id == "call_foreign"
            )
    ));
}

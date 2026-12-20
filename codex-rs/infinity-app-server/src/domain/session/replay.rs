use super::SessionCallback;
use codex_app_server_protocol::ThreadHistoryBuilder;
use codex_app_server_protocol::Turn;
use codex_history::InitialHistory;
use codex_history::RolloutItem;
use codex_protocol::protocol::Event;
use codex_rollout::persisted_rollout_item;
#[cfg(test)]
use std::fs::File;
#[cfg(test)]
use std::io::BufRead;
#[cfg(test)]
use std::io::BufReader;
#[cfg(test)]
use std::path::Path;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct ThreadEventSnapshot {
    pub(crate) session_configured: Option<Event>,
    pub(crate) turns: Vec<Turn>,
}

impl ThreadEventSnapshot {
    pub(crate) fn from_initial_history(history: &InitialHistory) -> Self {
        match history {
            InitialHistory::New | InitialHistory::Cleared => Self::from_rollout_items(&[]),
            InitialHistory::Resumed(resumed) => Self::from_rollout_items(&resumed.history),
            InitialHistory::Forked(items) => Self::from_rollout_items(items),
        }
    }

    #[cfg(test)]
    pub(crate) fn from_rollout_file(path: &Path) -> Result<Self, std::io::Error> {
        let file = File::open(path)?;
        let reader = BufReader::new(file);
        let mut items = Vec::new();

        for line in reader.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let parsed = codex_rollout::parse_rollout_line(&line).map_err(|err| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("Invalid rollout line JSON: {err}; line={line}"),
                )
            })?;
            items.push(parsed.item);
        }

        Ok(Self::from_rollout_items(&items))
    }

    fn from_rollout_items(items: &[RolloutItem]) -> Self {
        Self {
            session_configured: None,
            turns: build_api_turns_from_rollout_items(items),
        }
    }
}

pub(crate) fn build_api_turns_from_rollout_items(items: &[RolloutItem]) -> Vec<Turn> {
    let history_mode = items
        .iter()
        .find_map(|item| match item {
            RolloutItem::SessionMeta(line) => Some(line.meta.history_mode),
            _ => None,
        })
        .unwrap_or_default();
    let mut builder = ThreadHistoryBuilder::new();
    for item in items {
        if let Some(persisted) = persisted_rollout_item(item, history_mode) {
            builder.handle_rollout_item(persisted.as_ref());
        }
    }
    builder.finish()
}

pub(crate) fn replay_thread_snapshot(
    callback: &Arc<dyn SessionCallback>,
    thread_id: codex_protocol::ThreadId,
    snapshot: &ThreadEventSnapshot,
) -> usize {
    let replay_item_count = snapshot
        .turns
        .iter()
        .map(|turn| turn.items.len())
        .sum::<usize>();

    let mut emitted_count = 0;
    if let Some(event) = snapshot.session_configured.clone() {
        callback.on_event(thread_id, event, true);
        emitted_count += 1;
    }
    if replay_item_count > 0 {
        callback.on_replay_snapshot(thread_id, snapshot);
        emitted_count += replay_item_count;
    }
    emitted_count
}

#[cfg(test)]
mod tests {
    use super::ThreadEventSnapshot;
    use codex_app_server_protocol::ThreadItem;
    use codex_app_server_protocol::ThreadItemPayload;
    use codex_history::InitialHistory;
    use codex_history::ResumedHistory;
    use codex_history::RolloutItem;
    use codex_history::RolloutLine;
    use codex_protocol::ThreadId;
    use codex_protocol::items::DynamicToolCallItem;
    use codex_protocol::items::DynamicToolCallStatus;
    use codex_protocol::items::TurnItem;
    use codex_protocol::protocol::ItemCompletedEvent;
    use codex_protocol::protocol::SessionMeta;
    use codex_protocol::protocol::SessionMetaLine;
    use codex_protocol::protocol::ThreadHistoryMode;
    use codex_protocol::protocol::WebSearchBeginEvent;
    use codex_protocol::protocol::WebSearchEndEvent;
    use pretty_assertions::assert_eq;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn rollout_response_item_developer_is_not_rendered_into_turns() {
        let mut file = NamedTempFile::new().expect("create temp file");
        let line = RolloutLine {
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            ordinal: None,
            item: RolloutItem::ResponseItem(
                codex_protocol::models::ResponseItem::Message {
                    id: Some(codex_protocol::ResponseItemId::from_server(
                        "assistant-1".to_string(),
                    )),
                    role: "assistant".to_string(),
                    content: vec![codex_protocol::models::ContentItem::OutputText {
                        text: "hello".to_string(),
                        annotations: None,
                        logprobs: None,
                    }],
                    phase: None,
                    internal_chat_message_metadata_passthrough: None,
                    encrypted_content: None,
                    status: None,
                }
                .into(),
            ),
        };
        let json = serde_json::to_string(&line).expect("serialize rollout line");
        writeln!(file, "{json}").expect("write rollout line");

        let snapshot = ThreadEventSnapshot::from_rollout_file(file.path()).expect("read snapshot");
        assert!(snapshot.turns.is_empty());
    }

    #[test]
    fn initial_history_uses_standard_turn_reconstruction() {
        let item = RolloutItem::EventMsg(codex_protocol::protocol::EventMsg::TurnStarted(
            codex_protocol::protocol::TurnStartedEvent {
                turn_id: "turn-1".to_string(),
                root_turn_id: None,
                turn_attribution: None,
                trace_id: None,
                started_at: None,
                model_context_window: None,
                collaboration_mode_kind: Default::default(),
            },
        ));
        let history = InitialHistory::Resumed(ResumedHistory {
            conversation_id: ThreadId::default(),
            history: vec![item].into(),
            history_revision: None,
            rollout_path: None,
        });

        let snapshot = ThreadEventSnapshot::from_initial_history(&history);

        assert_eq!(snapshot.turns.len(), 1);
        assert_eq!(snapshot.turns[0].id, "turn-1");
    }

    #[test]
    fn replay_uses_limited_rollout_persistence_semantics() {
        let items = vec![RolloutItem::EventMsg(
            codex_protocol::protocol::EventMsg::WebSearchBegin(WebSearchBeginEvent {
                call_id: "web-search-1".to_string(),
            }),
        )];

        let snapshot = ThreadEventSnapshot::from_rollout_items(&items);

        assert!(snapshot.turns.is_empty());
    }

    #[test]
    fn replay_keeps_limited_web_search_completion_events() {
        let items = vec![RolloutItem::EventMsg(
            codex_protocol::protocol::EventMsg::WebSearchEnd(WebSearchEndEvent {
                call_id: "web-search-1".to_string(),
                query: "rust news".to_string(),
                action: codex_protocol::models::WebSearchAction::Search {
                    query: Some("rust news".to_string()),
                    queries: None,
                },
                results: None,
            }),
        )];

        let snapshot = ThreadEventSnapshot::from_rollout_items(&items);

        assert_eq!(snapshot.turns.len(), 1);
        assert_eq!(snapshot.turns[0].items.len(), 1);
        assert!(matches!(
            &snapshot.turns[0].items[0].payload,
            ThreadItemPayload::WebSearch(_)
        ));
    }

    #[test]
    fn paginated_replay_keeps_completed_dynamic_tool_calls() {
        let thread_id = ThreadId::default();
        let items = vec![
            RolloutItem::SessionMeta(Box::new(SessionMetaLine {
                meta: SessionMeta {
                    id: thread_id,
                    session_id: thread_id.into(),
                    history_mode: ThreadHistoryMode::Paginated,
                    ..SessionMeta::default()
                },
                git: None,
            })),
            RolloutItem::EventMsg(codex_protocol::protocol::EventMsg::TurnStarted(
                codex_protocol::protocol::TurnStartedEvent {
                    turn_id: "turn-1".to_string(),
                    root_turn_id: None,
                    turn_attribution: None,
                    trace_id: None,
                    started_at: None,
                    model_context_window: None,
                    collaboration_mode_kind: Default::default(),
                },
            )),
            RolloutItem::EventMsg(codex_protocol::protocol::EventMsg::ItemCompleted(
                ItemCompletedEvent {
                    thread_id,
                    turn_id: "turn-1".to_string(),
                    item: TurnItem::DynamicToolCall(DynamicToolCallItem {
                        id: "plugin-call-1".to_string(),
                        namespace: Some("app_plugin".to_string()),
                        tool: "run".to_string(),
                        arguments: serde_json::json!({"pluginId": "demo"}),
                        status: DynamicToolCallStatus::Completed,
                        content_items: None,
                        success: Some(true),
                        error: None,
                        duration: None,
                    }),
                    started_at_ms: Some(10),
                    completed_at_ms: 20,
                    content_token_count: None,
                },
            )),
        ];

        let snapshot = ThreadEventSnapshot::from_rollout_items(&items);

        assert_eq!(snapshot.turns.len(), 1);
        assert!(matches!(
            snapshot.turns[0].items.as_slice(),
            [ThreadItem {
                payload: ThreadItemPayload::DynamicToolCall {
                    namespace: Some(namespace),
                    tool,
                    ..
                },
                started_at_ms: Some(10),
                completed_at_ms: Some(20),
            }] if namespace == "app_plugin" && tool == "run"
        ));
    }

    #[test]
    fn rollout_invalid_json_returns_error() {
        let mut file = NamedTempFile::new().expect("create temp file");
        writeln!(file, "{{not-json").expect("write invalid json");
        let err = ThreadEventSnapshot::from_rollout_file(file.path()).expect_err("must fail");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }
}

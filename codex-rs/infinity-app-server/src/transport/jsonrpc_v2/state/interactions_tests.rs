use super::*;
use pretty_assertions::assert_eq;

fn input(thread_id: ThreadId, turn_id: &str) -> PendingRequest {
    PendingRequest::ToolUserInput {
        thread_id,
        params: Box::new(codex_app_server_protocol::ToolRequestUserInputParams {
            thread_id: thread_id.to_string(),
            turn_id: turn_id.into(),
            item_id: "question".into(),
            questions: vec![],
            is_blocking: true,
            auto_resolution_ms: None,
        }),
    }
}

fn elicitation(thread_id: ThreadId, server_name: &str) -> PendingRequest {
    PendingRequest::McpServerElicitation {
        thread_id,
        server_name: server_name.into(),
        request_id: codex_protocol::mcp::RequestId::Integer(1),
        params: Box::new(
            codex_app_server_protocol::McpServerElicitationRequestParams {
                thread_id: thread_id.to_string(),
                turn_id: Some("turn".into()),
                server_name: server_name.into(),
                request: codex_app_server_protocol::McpServerElicitationRequest::Url {
                    meta: None,
                    message: "Authorize".into(),
                    url: "https://example.test/authorize".into(),
                    elicitation_id: "auth".into(),
                },
            },
        ),
    }
}

#[test]
fn abandoned_elicitation_resolves_only_its_thread_and_server() {
    let state = JsonRpcState::new();
    let thread = ThreadId::new();
    let other_thread = ThreadId::new();
    let own = state.next_request_id();
    let other_server = state.next_request_id();
    let other = state.next_request_id();
    state.remember_pending(own.clone(), elicitation(thread, "first"));
    state.remember_pending(other_server.clone(), elicitation(thread, "second"));
    state.remember_pending(other.clone(), elicitation(other_thread, "first"));
    state.resolve_mcp_elicitation(
        &thread,
        "first",
        &codex_protocol::mcp::RequestId::Integer(1),
    );
    assert_eq!(
        state.resolved_interactions(vec![InteractionReference {
            thread_id: thread,
            request_id: own.clone()
        }]),
        vec![InteractionReference {
            thread_id: thread,
            request_id: own
        }]
    );
    let remaining = state.pending_interactions(&[thread, other_thread]);
    assert_eq!(remaining.len(), 2);
    assert_eq!(remaining[0].id(), &other_server);
    assert_eq!(remaining[1].id(), &other);
}

#[test]
fn canceled_network_prompt_resolves_only_its_own_thread() {
    let state = JsonRpcState::new();
    let thread = ThreadId::new();
    let other_thread = ThreadId::new();
    let register = |owner: ThreadId| {
        let request_id = state.next_request_id();
        let params = serde_json::from_value(serde_json::json!({
            "threadId": owner,
            "turnId": "turn",
            "itemId": "exec",
            "startedAtMs": 0,
            "approvalId": "network",
            "networkApprovalContext": { "host": "example.test", "protocol": "https" },
        }))
        .expect("valid network approval request");
        state.remember_pending(
            request_id.clone(),
            PendingRequest::CommandApproval {
                thread_id: owner,
                item_id: "network".to_string(),
                params: Box::new(params),
            },
        );
        request_id
    };
    let own = register(thread);
    let other = register(other_thread);

    state.resolve_network_approval(thread, "network");

    assert_eq!(
        state.resolved_interactions(vec![InteractionReference {
            thread_id: thread,
            request_id: own.clone(),
        }]),
        vec![InteractionReference {
            thread_id: thread,
            request_id: own
        }],
    );
    let remaining = state.pending_interactions(&[thread, other_thread]);
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id(), &other);
}

#[test]
fn reconnect_preserves_pending_but_completed_turn_and_restart_resolve_it() {
    let state = JsonRpcState::new();
    let thread_id = ThreadId::new();
    let request = InteractionReference {
        thread_id,
        request_id: state.next_request_id(),
    };
    state.remember_pending(request.request_id.clone(), input(thread_id, "turn-a"));
    state.remove_connection(1);
    assert_eq!(state.resolved_interactions(vec![request.clone()]), vec![]);
    state.resolve_turn_interactions(&thread_id, "turn-b");
    assert_eq!(state.resolved_interactions(vec![request.clone()]), vec![]);
    state.resolve_turn_interactions(&thread_id, "turn-a");
    assert_eq!(
        state.resolved_interactions(vec![request.clone()]),
        vec![request.clone()]
    );
    assert_eq!(
        JsonRpcState::new().resolved_interactions(vec![request.clone()]),
        vec![request]
    );
}

#[test]
fn request_check_does_not_accept_another_thread_or_consume_active_request() {
    let state = JsonRpcState::new();
    let thread_id = ThreadId::new();
    let id = state.next_request_id();
    state.remember_pending(id.clone(), input(thread_id, "turn"));
    let wrong_thread = InteractionReference {
        thread_id: ThreadId::new(),
        request_id: id.clone(),
    };
    assert_eq!(
        state.resolved_interactions(vec![wrong_thread.clone()]),
        vec![wrong_thread]
    );
    assert_eq!(
        state.resolved_interactions(vec![InteractionReference {
            thread_id,
            request_id: id.clone()
        }]),
        vec![]
    );
    assert!(state.take_pending(&id, 1).is_some());
    assert_eq!(state.pending_interactions(&[thread_id]), vec![]);
}

#[test]
fn restore_keeps_original_id_and_payload_without_consuming_or_leaking_other_threads() {
    let state = JsonRpcState::new();
    let thread_id = ThreadId::new();
    let id = state.next_request_id();
    state.remember_pending(id.clone(), input(thread_id, "turn"));
    state.remember_pending(state.next_request_id(), input(ThreadId::new(), "other"));
    state.remember_pending(
        state.next_request_id(),
        PendingRequest::DynamicToolCall {
            request: crate::transport::jsonrpc_v2::state::DynamicToolCallRequest {
                thread_id,
                call_id: "dynamic".into(),
            },
            recipient_connection_ids: std::collections::HashSet::from([2]),
        },
    );
    state.remove_connection(1);
    let expected = serde_json::json!([{
        "id": id, "method": "item/tool/requestUserInput", "params": {
            "threadId": thread_id, "turnId": "turn", "itemId": "question", "questions": [],
            "isBlocking": true, "autoResolutionMs": null,
        }
    }]);
    assert_eq!(
        serde_json::to_value(state.pending_interactions(&[thread_id])).unwrap(),
        expected
    );
    assert_eq!(
        serde_json::to_value(state.pending_interactions(&[thread_id])).unwrap(),
        expected
    );
    state.resolve_turn_interactions(&thread_id, "turn");
    assert_eq!(state.pending_interactions(&[thread_id]), vec![]);
}

#[test]
fn restores_arrival_order_after_removing_middle_request() {
    let state = JsonRpcState::new();
    let thread_id = ThreadId::new();
    let ids = [
        state.next_request_id(),
        state.next_request_id(),
        state.next_request_id(),
    ];
    for id in &ids {
        state.remember_pending(id.clone(), input(thread_id, "turn"));
    }
    state.take_pending(&ids[1], 1).expect("pending request");
    let restored = serde_json::to_value(state.pending_interactions(&[thread_id])).unwrap();
    assert_eq!(
        restored
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value["id"].clone())
            .collect::<Vec<_>>(),
        vec![
            serde_json::to_value(&ids[0]).unwrap(),
            serde_json::to_value(&ids[2]).unwrap()
        ]
    );
}

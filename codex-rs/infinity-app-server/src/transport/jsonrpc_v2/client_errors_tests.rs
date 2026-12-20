use super::*;
use pretty_assertions::assert_eq;

fn rpc_error() -> JSONRPCErrorError {
    JSONRPCErrorError {
        code: -32602,
        message: "unsupported input".into(),
        data: None,
    }
}

#[test]
fn failed_command_approval_denies_the_original_item_and_turn() -> anyhow::Result<()> {
    let thread_id = ThreadId::new();
    let params = serde_json::from_value(serde_json::json!({
        "threadId": thread_id.to_string(), "turnId": "turn", "itemId": "command", "startedAtMs": 0,
    }))?;
    let (owner, op) = rejected_request(
        PendingRequest::CommandApproval {
            thread_id,
            item_id: "command".into(),
            params: Box::new(params),
        },
        rpc_error(),
    );
    assert_eq!(owner, thread_id);
    let Op::ExecApproval {
        id,
        turn_id,
        decision,
    } = op
    else {
        panic!("expected rejected command approval");
    };
    assert_eq!(id, "command");
    assert_eq!(turn_id.as_deref(), Some("turn"));
    assert_eq!(
        decision,
        ReviewDecision::denied("Client request failed (-32602): unsupported input")
    );
    Ok(())
}

#[test]
fn failed_file_approval_denies_the_original_patch() -> anyhow::Result<()> {
    let thread_id = ThreadId::new();
    let params = serde_json::from_value(serde_json::json!({
        "threadId": thread_id.to_string(), "turnId": "turn", "itemId": "patch", "startedAtMs": 0,
    }))?;
    let (owner, op) = rejected_request(
        PendingRequest::FileChangeApproval {
            thread_id,
            item_id: "patch".into(),
            params: Box::new(params),
        },
        rpc_error(),
    );
    assert_eq!(owner, thread_id);
    let Op::PatchApproval { id, decision } = op else {
        panic!("expected rejected patch approval");
    };
    assert_eq!(id, "patch");
    assert_eq!(
        decision,
        ReviewDecision::denied("Client request failed (-32602): unsupported input")
    );
    Ok(())
}

#[test]
fn failed_user_input_ends_its_turn_wait_with_upstream_empty_answer_semantics() {
    let thread_id = ThreadId::new();
    let params = codex_app_server_protocol::ToolRequestUserInputParams {
        thread_id: thread_id.to_string(),
        turn_id: "turn".into(),
        item_id: "question".into(),
        questions: vec![],
        is_blocking: true,
        auto_resolution_ms: None,
    };
    let (owner, op) = rejected_request(
        PendingRequest::ToolUserInput {
            thread_id,
            params: Box::new(params),
        },
        rpc_error(),
    );
    assert_eq!(owner, thread_id);
    let Op::UserInputAnswer { id, response } = op else {
        panic!("expected user input response");
    };
    assert_eq!(id, "turn");
    assert_eq!(
        response,
        RequestUserInputResponse {
            answers: HashMap::new(),
        }
    );
}

#[test]
fn failed_dynamic_tool_preserves_error_in_a_failed_result() {
    let thread_id = ThreadId::new();
    let pending = PendingRequest::DynamicToolCall {
        request: super::super::state::DynamicToolCallRequest {
            thread_id,
            call_id: "call".into(),
        },
        recipient_connection_ids: std::collections::HashSet::from([1]),
    };
    let (owner, op) = rejected_request(
        pending,
        JSONRPCErrorError {
            code: -32602,
            message: "unsupported input".into(),
            data: None,
        },
    );
    assert_eq!(owner, thread_id);
    let Op::DynamicToolResponse { id, response } = op else {
        panic!("expected dynamic tool failure");
    };
    assert_eq!(id, "call");
    assert!(!response.success);
    assert_eq!(
        response.content_items,
        vec![DynamicToolCallOutputContentItem::InputText {
            text: "Client request failed (-32602): unsupported input".into()
        }]
    );
}

#[test]
fn failed_elicitation_cancels_the_original_server_request_without_content() {
    let thread_id = ThreadId::new();
    let core_id = codex_protocol::mcp::RequestId::Integer(7);
    let pending = PendingRequest::McpServerElicitation {
        thread_id,
        server_name: "server".into(),
        request_id: core_id.clone(),
        params: Box::new(
            codex_app_server_protocol::McpServerElicitationRequestParams {
                thread_id: thread_id.to_string(),
                turn_id: None,
                server_name: "server".into(),
                request: codex_app_server_protocol::McpServerElicitationRequest::UserVerification {
                    meta: None,
                    title: "Verify".into(),
                    description: "Authorize".into(),
                    challenge: "challenge".into(),
                },
            },
        ),
    };
    let (owner, op) = rejected_request(
        pending,
        JSONRPCErrorError {
            code: -32602,
            message: "unsupported verification".into(),
            data: None,
        },
    );
    assert_eq!(owner, thread_id);
    let Op::ResolveElicitation {
        server_name,
        request_id,
        decision,
        content,
        meta,
    } = op
    else {
        panic!("expected elicitation cancellation");
    };
    assert_eq!(server_name, "server");
    assert_eq!(request_id, core_id);
    assert_eq!(decision, ElicitationAction::Cancel);
    assert!(content.is_none());
    assert!(meta.is_none());
}

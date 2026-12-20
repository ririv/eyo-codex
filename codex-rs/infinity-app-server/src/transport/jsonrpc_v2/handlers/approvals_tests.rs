use super::*;
use pretty_assertions::assert_eq;

#[test]
fn user_input_reply_uses_turn_identity_not_tool_item_identity() {
    let params = v2::ToolRequestUserInputParams {
        thread_id: "thread".into(),
        turn_id: "turn".into(),
        item_id: "tool-call".into(),
        questions: vec![],
        is_blocking: true,
        auto_resolution_ms: None,
    };
    let response = RequestUserInputResponse {
        answers: std::collections::HashMap::from([(
            "question".into(),
            codex_protocol::request_user_input::RequestUserInputAnswer {
                answers: vec!["answer".into()],
            },
        )]),
    };
    let expected = response.clone();
    let Op::UserInputAnswer { id, response } = user_input_answer(params, response) else {
        panic!("expected input answer");
    };
    assert_eq!(id, "turn");
    assert_eq!(response, expected);
}

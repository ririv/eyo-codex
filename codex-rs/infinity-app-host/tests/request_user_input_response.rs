use codex_protocol::request_user_input::RequestUserInputAnswer;
use codex_protocol::request_user_input::RequestUserInputResponse;
use pretty_assertions::assert_eq;
use serde_json::json;

#[test]
fn request_user_input_response_serializes_answers_field() {
    let response = RequestUserInputResponse {
        answers: std::collections::HashMap::from([(
            "q1".to_string(),
            RequestUserInputAnswer {
                answers: vec!["A".to_string(), "user_note: X".to_string()],
            },
        )]),
    };

    let value = serde_json::to_value(response).expect("serialize response");
    let expected = json!({
        "answers": {
            "q1": {
                "answers": ["A", "user_note: X"]
            }
        }
    });
    assert_eq!(expected, value);
}

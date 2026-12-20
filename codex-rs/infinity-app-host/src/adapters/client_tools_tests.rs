use super::*;
use serde_json::json;

fn output(items: Value) -> Output {
    Output(DynamicToolResponse {
        success: true,
        content_items: serde_json::from_value(items).unwrap(),
    })
}

fn payload() -> ToolPayload {
    ToolPayload::Function { arguments: "{}".into() }
}

#[test]
fn screenshot_keeps_wire_items_but_code_mode_gets_fields_and_image() {
    let text = "{\n  \"width\":1080, \"height\":2400, \"geometryId\":\"g1\"\n}";
    let url = "data:image/jpeg;base64,YQ==";
    let result = output(json!([
        {"type":"inputText","text":text},
        {"type":"inputImage","imageUrl":url}
    ]));
    let expected = json!({"width":1080,"height":2400,"geometryId":"g1","image":url});
    assert_eq!(result.code_mode_result(&payload()).into_json(), expected);
    let wire = serde_json::to_value(result.to_response_item("call", &payload())).unwrap();
    assert_eq!(wire["output"][0]["text"], text);
    assert_eq!(wire["output"][1]["image_url"], url);
    assert_eq!(Box::new(result).into_code_mode_result(&payload()).into_json(), expected);
}

#[test]
fn code_mode_decodes_only_complete_objects_and_arrays() {
    for (text, expected) in [
        (r#"{"nodes":[1,2]}"#, json!({"nodes":[1,2]})),
        (" [1,2] ", json!([1,2])),
        ("123", json!("123")),
        ("line one\nline two", json!("line one\nline two")),
        ("{incomplete", json!("{incomplete")),
    ] {
        let result = output(json!([{"type":"inputText","text":text}]));
        assert_eq!(result.code_mode_result(&payload()).into_json(), expected);
    }
}

#[test]
fn code_mode_preserves_media_urls_collisions_and_part_order() {
    let url = "https://example.org/a.png";
    let image = json!({"type":"inputImage","imageUrl":url});
    let audio = json!({"type":"inputAudio","audioUrl":"data:audio/wav;base64,YQ=="});
    let text = json!({"type":"inputText","text":r#"{"image":"label"}"#});
    let value = |items| output(items).code_mode_result(&payload()).into_json();
    assert_eq!(value(json!([image])), json!({"image":url}));
    assert_eq!(value(json!([text,image])), json!([{"text":{"image":"label"}},{"image":url}]));
    assert_eq!(value(json!([image,audio,image])), json!([
        {"image":url},{"audio":"data:audio/wav;base64,YQ=="},{"image":url}
    ]));
}

struct Answer(&'static str);

#[async_trait::async_trait]
impl ClientToolCallback for Answer {
    async fn execute(&self, _request: ClientToolRequest) -> ClientToolResult {
        Ok(DynamicToolResponse {
            success: true,
            content_items: vec![DynamicToolCallOutputContentItem::InputText {
                text: self.0.to_owned(),
            }],
        })
    }
}

fn catalog(name: &str) -> Vec<CatalogGroup> {
    serde_json::from_value(json!([{
        "scope": "anyEnvironment",
        "tools": [{"type":"function", "name":name, "description":"Test client tool",
            "inputSchema":{"type":"object","properties":{}}, "deferLoading": false}],
    }]))
    .unwrap()
}

#[tokio::test]
async fn one_registration_interface_dispatches_using_scope_and_callback() {
    let registry = ClientTools::default();
    let only_this_thread = ThreadId::new();
    let other_thread = ThreadId::new();

    registry
        .register(catalog("always"), |_| true, Arc::new(Answer("always")))
        .unwrap();
    let scoped = registry
        .register(
            catalog("scoped"),
            move |thread| thread == only_this_thread,
            Arc::new(Answer("scoped")),
        )
        .unwrap();

    let available = registry.available_tools(only_this_thread);
    assert_eq!(available.len(), 2);
    assert_eq!(registry.available_tools(other_thread).len(), 1);
    for (definition, registration) in &available {
        let result = registration
            .callback
            .execute(ClientToolRequest {
                thread_id: only_this_thread,
                turn_id: "turn".to_owned(),
                call_id: "call".to_owned(),
                namespace: None,
                tool: definition.name.name.clone(),
                arguments: json!({}),
                local_execution: None,
            })
            .await
            .unwrap();
        assert_eq!(
            result.content_items,
            vec![DynamicToolCallOutputContentItem::InputText {
                text: definition.name.name.clone(),
            }]
        );
    }

    registry.remove(scoped);
    assert!(!available[1].1.is_available(only_this_thread));
    assert_eq!(registry.available_tools(only_this_thread).len(), 1);
}

#[test]
fn same_name_is_allowed_in_disjoint_scopes_and_hidden_when_ambiguous() {
    let registry = ClientTools::default();
    let first = ThreadId::new();
    let second = ThreadId::new();
    registry
        .register(
            catalog("shared"),
            move |thread| thread == first,
            Arc::new(Answer("first")),
        )
        .unwrap();
    registry
        .register(
            catalog("shared"),
            move |thread| thread == second,
            Arc::new(Answer("second")),
        )
        .unwrap();
    assert_eq!(registry.available_tools(first).len(), 1);
    assert_eq!(registry.available_tools(second).len(), 1);
    let (definition, original_owner) = registry.available_tools(first).pop().unwrap();
    assert!(registry.is_unique_owner(first, &definition.name, &original_owner));

    let overlapping = registry
        .register(
            catalog("shared"),
            move |thread| thread == first,
            Arc::new(Answer("other")),
        )
        .unwrap();
    assert!(registry.available_tools(first).is_empty());
    assert_eq!(registry.available_tools(second).len(), 1);
    assert!(!registry.is_unique_owner(first, &definition.name, &original_owner));
    registry.remove(overlapping);
    assert_eq!(registry.available_tools(first).len(), 1);
}

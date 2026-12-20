//! 客户端工具对 Infinity 客户端使用独立的时间线类型。

use serde_json::Value;

pub(super) fn project(item: &mut Value) {
    // 上游时间线负责持久化，类型名只在 Infinity 的传输边界更换。
    if item.get("type").and_then(Value::as_str) == Some("dynamicToolCall") {
        item["type"] = Value::String("clientToolCall".into());
    }
}

#[cfg(test)]
mod tests {
    use super::project;
    use serde_json::json;

    #[test]
    fn preserves_payload_and_changes_only_the_client_tool_discriminator() {
        let mut item = json!({
            "type":"dynamicToolCall","id":"call-1","namespace":"app_ui","tool":"get_client_info",
            "arguments":{"format":"text"},"status":"completed","startedAtMs":17,
            "contentItems":[{"type":"inputText","text":"result"}]
        });
        let mut expected = item.clone();
        expected["type"] = json!("clientToolCall");
        project(&mut item);
        assert_eq!(item, expected);
        let mut mcp = json!({"type":"mcpToolCall","id":"call-2"});
        project(&mut mcp);
        assert_eq!(mcp, json!({"type":"mcpToolCall","id":"call-2"}));
    }
}

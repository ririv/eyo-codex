//! Infinity 的时间线投影。上游执行与持久化保留原始条目。

use super::client_tool_item;
use codex_shell_command::bash::extract_bash_command;
use serde_json::Value;

pub(crate) fn project_event(message: &mut Value) {
    match message.get("method").and_then(Value::as_str) {
        Some("rawResponseItem/completed") => super::agent_task_presentation::project_event(message),
        Some("item/started" | "item/completed") => {
            if let Some(item) = message.pointer_mut("/params/item") {
                project_item(item);
            }
        }
        Some("turn/started" | "turn/completed") => {
            if let Some(turn) = message.pointer_mut("/params/turn") {
                project_turn(turn);
            }
        }
        Some("thread/started") => {
            if let Some(thread) = message.pointer_mut("/params/thread") {
                project_thread(thread);
            }
        }
        Some("thread/search/partial") => {
            if let Some(params) = message.get_mut("params") {
                project_search_results(params);
            }
        }
        Some("item/commandExecution/requestApproval") => {
            if let Some(params) = message.get_mut("params")
                && params.get("kind").and_then(Value::as_str) == Some("command")
                && params.get("approvalId").is_none_or(Value::is_null)
                && params
                    .get("networkApprovalContext")
                    .is_none_or(Value::is_null)
            {
                project_command(params);
            }
        }
        _ => {}
    }
}

pub(super) fn project_response(method: &str, result: &mut Value) {
    match method {
        "thread/read" | "thread/start" | "thread/resume" | "thread/fork" | "thread/revert"
        | "thread/unarchive" => {
            if let Some(thread) = result.get_mut("thread") {
                project_thread(thread);
            }
            if let Some(page) = result.get_mut("initialTurnsPage") {
                project_turn_page(page);
            }
        }
        "thread/list" => {
            if let Some(threads) = result.get_mut("data").and_then(Value::as_array_mut) {
                threads.iter_mut().for_each(project_thread);
            }
        }
        "turn/start" | "thread/queue/start" => {
            if let Some(turn) = result.get_mut("turn") {
                project_turn(turn);
            }
        }
        "thread/turns/list" => project_turn_page(result),
        "thread/search" | "thread/search/stream" => project_search_results(result),
        "thread/items/list" | "thread/items/read" => {
            if let Some(entries) = result.get_mut("data").and_then(Value::as_array_mut) {
                entries.iter_mut().for_each(project_entry);
            }
        }
        "thread/timeline/list" => {
            if let Some(entries) = result.get_mut("data").and_then(Value::as_array_mut) {
                for entry in entries {
                    if entry.get("type").and_then(Value::as_str) == Some("item") {
                        project_entry(entry);
                    }
                }
            }
        }
        _ => {}
    }
}

fn project_entry(entry: &mut Value) {
    if let Some(item) = entry.get_mut("item") {
        project_item(item);
    }
}

fn project_search_results(value: &mut Value) {
    if let Some(results) = value.get_mut("data").and_then(Value::as_array_mut) {
        for result in results {
            if let Some(thread) = result.get_mut("thread") {
                project_thread(thread);
            }
        }
    }
}

fn project_turn_page(page: &mut Value) {
    if let Some(turns) = page.get_mut("data").and_then(Value::as_array_mut) {
        turns.iter_mut().for_each(project_turn);
    }
}

fn project_thread(thread: &mut Value) {
    if let Some(turns) = thread.get_mut("turns").and_then(Value::as_array_mut) {
        turns.iter_mut().for_each(project_turn);
    }
}

fn project_turn(turn: &mut Value) {
    if let Some(items) = turn.get_mut("items").and_then(Value::as_array_mut) {
        items.iter_mut().for_each(project_item);
    }
}

fn project_item(item: &mut Value) {
    client_tool_item::project(item);
    match item.get("type").and_then(Value::as_str) {
        Some("commandExecution")
            if item.get("source").and_then(Value::as_str) == Some("unifiedExecStartup") =>
        {
            project_command(item);
        }
        _ => {}
    }
}

fn project_command(value: &mut Value) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    let Some(command) = object.get("command").and_then(Value::as_str) else {
        return;
    };
    let Some(argv) = shlex::split(command) else {
        return;
    };
    // 上游用 shlex 拼出命令。只认能还原为同一串文本的标准外壳，不按前缀裁剪。
    if !shlex::try_join(argv.iter().map(String::as_str)).is_ok_and(|joined| joined == command) {
        return;
    }
    if let Some((_, script)) = extract_bash_command(&argv)
        && !script.trim().is_empty()
    {
        object.insert(
            "infinityDisplayCommand".into(),
            Value::String(script.to_owned()),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn command(script: &str) -> String {
        shlex::try_join(["/system/bin/sh", "-lc", script]).unwrap()
    }

    fn item(source: &str, command: &str) -> Value {
        json!({"type": "commandExecution", "source": source, "command": command})
    }

    #[test]
    fn decodes_one_shell_layer_for_live_items_without_losing_quotes_or_newlines() {
        let script = "sh -c 'printf \"%s\\n\" \"hello world\"'\nprintf '%s\\n' 完成";
        let wrapped = command(script);
        let mut event = json!({"method": "item/completed", "params": {"item": item("unifiedExecStartup", &wrapped)}});
        project_event(&mut event);
        assert_eq!(event["params"]["item"]["infinityDisplayCommand"], script);
        assert_eq!(event["params"]["item"]["command"], wrapped);
    }

    #[test]
    fn projects_history_but_leaves_other_item_sources_verbatim() {
        let wrapped = command("ls -l");
        let mut result = json!({"data": [{"items": [
            item("unifiedExecStartup", &wrapped), item("unifiedExecInteraction", &wrapped),
            item("userShell", &wrapped), json!({"type": "dynamicToolCall", "command": wrapped})
        ]}]});
        project_response("thread/turns/list", &mut result);
        let items = result["data"][0]["items"].as_array().unwrap();
        assert_eq!(items[0]["infinityDisplayCommand"], "ls -l");
        assert!(
            items[1..]
                .iter()
                .all(|item| item.get("infinityDisplayCommand").is_none())
        );
    }

    #[test]
    fn projects_client_tools_in_live_and_historical_timeline() {
        let upstream = json!({"type":"dynamicToolCall","id":"tool-1","namespace":"app_ui",
            "tool":"get_client_info","arguments":{},"status":"completed",
            "contentItems":[{"type":"inputText","text":"client info"}]});
        let mut expected = upstream.clone();
        expected["type"] = json!("clientToolCall");
        let mut live = json!({"method":"item/completed","params":{"item":upstream}});
        project_event(&mut live);
        assert_eq!(live["params"]["item"], expected);
        let mut history = json!({"data":[{"items":[upstream]}]});
        project_response("thread/turns/list", &mut history);
        assert_eq!(history["data"][0]["items"][0], expected);
        let mut reverted = json!({"thread":{"turns":[{"items":[upstream]}]}});
        project_response("thread/revert", &mut reverted);
        assert_eq!(reverted["thread"]["turns"][0]["items"][0], expected);
        let mut read = json!({"data":[{"turnId":"turn-1","item":upstream}]});
        project_response("thread/items/read", &mut read);
        assert_eq!(read["data"][0]["item"], expected);
        let mut timeline = json!({"data":[
            {"type":"turnStarted","turnId":"turn-1"},
            {"type":"item","turnId":"turn-1","item":upstream}
        ]});
        project_response("thread/timeline/list", &mut timeline);
        assert_eq!(timeline["data"][1]["item"], expected);
    }

    #[test]
    fn only_projects_standard_shell_approvals_and_preserves_full_command() {
        let wrapped = command("ls -l");
        for (kind, approval_id, network, expected) in [
            ("command", Value::Null, Value::Null, Some("ls -l")),
            ("command", json!("sub-command"), Value::Null, None),
            ("writeStdin", json!("stdin"), Value::Null, None),
            ("humanCommand", json!("human"), Value::Null, None),
            (
                "command",
                Value::Null,
                json!({"host": "example.invalid"}),
                None,
            ),
        ] {
            let mut event = json!({"method": "item/commandExecution/requestApproval", "params": {
                "kind": kind, "command": wrapped, "approvalId": approval_id, "networkApprovalContext": network
            }});
            project_event(&mut event);
            assert_eq!(event["params"]["infinityDisplayCommand"].as_str(), expected);
            assert_eq!(event["params"]["command"], wrapped);
        }
    }

    #[test]
    fn does_not_guess_from_noncanonical_or_non_wrapper_input() {
        for text in [
            "sh -c \"echo literal\"",
            "sh -c 'unclosed",
            "echo 'sh -c demo'",
            "sh -c 'echo demo' arg",
        ] {
            let mut value = item("unifiedExecStartup", text);
            project_item(&mut value);
            assert!(value.get("infinityDisplayCommand").is_none());
        }
    }
}

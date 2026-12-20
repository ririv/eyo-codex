//! 将公开的父代理任务投影为子会话的时间线条目；不转发原始模型上下文。

use super::JsonRpcContext;
use codex_history::RolloutItem;
use codex_protocol::ThreadId;
use codex_protocol::models::{ResponseItem, plaintext_agent_message_content};
use codex_thread_store::ReadThreadParams;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::Path;

fn task_item(item: &ResponseItem) -> Option<Value> {
    let ResponseItem::AgentMessage {
        id: Some(id),
        author,
        recipient,
        content,
        ..
    } = item
    else {
        return None;
    };
    let (parent, _) = recipient.rsplit_once('/')?;
    if parent.is_empty() || parent != author {
        return None;
    }
    let plaintext = plaintext_agent_message_content(content)?;
    // 仅投影发起新轮次的任务。严格核对信封与协议字段，不把其他上下文当作任务。
    let header =
        format!("Message Type: NEW_TASK\nTask name: {recipient}\nSender: {author}\nPayload:\n");
    let text = plaintext.strip_prefix(&header)?;
    if text.trim().is_empty() {
        return None;
    }
    Some(json!({ "type": "agentTaskMessage", "id": id.to_string(), "text": text }))
}

pub(super) fn project_event(message: &mut Value) {
    let Some(params) = message.get_mut("params").and_then(Value::as_object_mut) else {
        return;
    };
    let Some(raw) = params
        .get("item")
        .filter(|item| item.get("type").and_then(Value::as_str) == Some("agent_message"))
    else {
        return;
    };
    let Ok(item) = serde_json::from_value::<ResponseItem>(raw.clone()) else {
        return;
    };
    if let Some(item) = task_item(&item) {
        params.insert("item".into(), item);
        message["method"] = json!("item/completed");
    }
}

pub(super) async fn project_history(
    ctx: &JsonRpcContext,
    thread_id: ThreadId,
    method: &str,
    result: &mut Value,
) -> Result<(), String> {
    let turns = match method {
        "thread/turns/list" => result.get_mut("data"),
        "thread/resume" => result.pointer_mut("/initialTurnsPage/data"),
        "thread/read" => result.pointer_mut("/thread/turns"),
        _ => None,
    }
    .and_then(Value::as_array_mut);
    let Some(turns) = turns.filter(|turns| !turns.is_empty()) else {
        return Ok(());
    };
    let turn_ids = turns
        .iter()
        .filter(|turn| turn.get("itemsView").and_then(Value::as_str) == Some("full"))
        .filter_map(|turn| turn.get("id").and_then(Value::as_str))
        .map(str::to_owned)
        .collect::<HashSet<_>>();
    if turn_ids.is_empty() {
        return Ok(());
    }
    let thread = match ctx
        .thread_store
        .read_thread(ReadThreadParams {
            thread_id,
            include_archived: true,
            include_history: false,
        })
        .await
    {
        Ok(thread) => thread,
        Err(error) if error.is_missing_for_read(thread_id) => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    if thread.parent_thread_id.is_none() {
        return Ok(());
    }
    let Some(path) = thread.rollout_path else {
        return Ok(());
    };
    if let Ok(live) = ctx.thread_manager.get_thread(thread_id).await {
        live.flush_rollout()
            .await
            .map_err(|error| error.to_string())?;
    }
    let tasks = read_tasks(&path, &turn_ids)
        .await
        .map_err(|error| error.to_string())?;
    insert_tasks(turns, tasks);
    Ok(())
}

fn insert_tasks(turns: &mut [Value], mut tasks: HashMap<String, Vec<Value>>) {
    for turn in turns {
        let Some(id) = turn.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(mut task_items) = tasks.remove(id) else {
            continue;
        };
        let Some(items) = turn.get_mut("items").and_then(Value::as_array_mut) else {
            continue;
        };
        task_items.retain(|task| !items.iter().any(|item| item.get("id") == task.get("id")));
        task_items.append(items);
        *items = task_items;
    }
}

async fn read_tasks(
    path: &Path,
    turn_ids: &HashSet<String>,
) -> std::io::Result<HashMap<String, Vec<Value>>> {
    let mut tasks = HashMap::<String, Vec<Value>>::new();
    let mut reader = codex_rollout::open_rollout_line_reader(path).await?;
    while let Some(line) = reader.next_line().await? {
        if !line.contains("\"agent_message\"") {
            continue;
        }
        let record = codex_rollout::parse_rollout_line(&line)?;
        let RolloutItem::ResponseItem(response) = record.item else {
            continue;
        };
        let ResponseItem::AgentMessage {
            internal_chat_message_metadata_passthrough: Some(metadata),
            ..
        } = &response.item
        else {
            continue;
        };
        let Some(turn_id) = metadata
            .turn_id
            .as_ref()
            .filter(|id| turn_ids.contains(*id))
        else {
            continue;
        };
        if let Some(item) = task_item(&response.item) {
            tasks.entry(turn_id.clone()).or_default().push(item);
        }
    }
    Ok(tasks)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(author: &str, recipient: &str, id: &str, turn_id: &str) -> Value {
        json!({
            "type": "agent_message", "id": id, "author": author, "recipient": recipient,
            "content": [{
                "type": "input_text",
                "text": format!("Message Type: NEW_TASK\nTask name: {recipient}\nSender: {author}\nPayload:\n计算 37 × 23 + 19。"),
            }],
            "internal_chat_message_metadata_passthrough": { "turn_id": turn_id },
        })
    }

    #[test]
    fn projects_only_new_tasks_from_the_parent() {
        let mut event = json!({
            "method": "rawResponseItem/completed",
            "params": { "threadId": "child", "turnId": "t1", "item": task("/root", "/root/child", "amsg_1", "t1") },
        });
        project_event(&mut event);
        assert_eq!(event["method"], "item/completed");
        assert_eq!(
            event["params"]["item"],
            json!({
                "type": "agentTaskMessage", "id": "amsg_1", "text": "计算 37 × 23 + 19。",
            })
        );
        let not_from_parent: ResponseItem =
            serde_json::from_value(task("/root/sibling", "/root/child", "amsg_2", "t1")).unwrap();
        assert!(task_item(&not_from_parent).is_none());
    }

    #[tokio::test]
    async fn reads_only_the_requested_turn_and_does_not_duplicate_a_task() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("rollout.jsonl");
        let entry = |item| json!({ "timestamp": "2026-12-04T07:24:03Z", "type": "response_item", "payload": item });
        std::fs::write(
            &path,
            format!(
                "{}\n{}\n",
                entry(task("/root", "/root/child", "amsg_1", "t1")),
                entry(task("/root", "/root/child", "amsg_2", "t2")),
            ),
        )?;
        let tasks = read_tasks(&path, &HashSet::from(["t1".into()])).await?;
        let mut turns = [
            json!({ "id": "t1", "items": [] }),
            json!({ "id": "t2", "items": [] }),
        ];
        insert_tasks(&mut turns, tasks.clone());
        insert_tasks(&mut turns, tasks);
        assert_eq!(turns[0]["items"].as_array().unwrap().len(), 1);
        assert_eq!(turns[0]["items"][0]["id"], "amsg_1");
        assert_eq!(turns[1]["items"], json!([]));
        Ok(())
    }
}

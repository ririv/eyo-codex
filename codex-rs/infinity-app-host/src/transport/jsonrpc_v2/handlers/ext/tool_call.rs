//! Reads the persisted invocation and model-visible output for a timeline search item.

use crate::transport::jsonrpc_v2::{
    INTERNAL_ERROR_CODE, INVALID_PARAMS_ERROR_CODE, JsonRpcContext, jsonrpc_error, jsonrpc_response,
};
use codex_app_server_protocol::{JSONRPCErrorError, JSONRPCMessage, RequestId};
use codex_history::RolloutItem;
use codex_protocol::ThreadId;
use codex_protocol::models::{FunctionCallOutputBody, ResponseItem};
use codex_thread_store::ReadThreadParams;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Params {
    thread_id: ThreadId,
    call_id: String,
}

#[derive(Serialize)]
struct WebSearchCall {
    arguments: String,
    output: FunctionCallOutputBody,
    failed: bool,
}

pub(super) async fn read_web_search(
    ctx: &JsonRpcContext,
    connection_id: u64,
    id: RequestId,
    params: Params,
) -> JSONRPCMessage {
    if !ctx
        .jsonrpc_state
        .connection_subscribed_to(connection_id, &params.thread_id.to_string())
    {
        return jsonrpc_error(
            id,
            rpc_error(INVALID_PARAMS_ERROR_CODE, "当前连接没有订阅该会话"),
        );
    }
    let result = async {
        if let Ok(thread) = ctx.thread_manager.get_thread(params.thread_id).await {
            thread
                .flush_rollout()
                .await
                .map_err(|err| err.to_string())?;
        }
        let thread = ctx
            .thread_store
            .read_thread(ReadThreadParams {
                thread_id: params.thread_id,
                include_archived: true,
                include_history: false,
            })
            .await
            .map_err(|err| err.to_string())?;
        let path = thread
            .rollout_path
            .ok_or_else(|| "该会话没有本地调用记录".to_owned())?;
        find_web_search(&path, &params.call_id)
            .await
            .map_err(|err| err.to_string())
    }
    .await;

    match result {
        Ok(call) => jsonrpc_response(id, call),
        Err(error) => jsonrpc_error(id, rpc_error(INTERNAL_ERROR_CODE, &error)),
    }
}

fn rpc_error(code: i64, message: &str) -> JSONRPCErrorError {
    JSONRPCErrorError {
        code,
        message: message.to_owned(),
        data: None,
    }
}

async fn find_web_search(path: &Path, call_id: &str) -> std::io::Result<Option<WebSearchCall>> {
    let mut reader = codex_rollout::open_rollout_line_reader(path).await?;
    let mut arguments = None;
    while let Some(line) = reader.next_line().await? {
        // 只解析可能属于目标调用的行，不把整段历史载入内存或交给前端。
        if !line.contains(call_id) {
            continue;
        }
        let record = codex_rollout::parse_rollout_line(&line)?;
        let RolloutItem::ResponseItem(response) = record.item else {
            continue;
        };
        match response.item {
            ResponseItem::FunctionCall {
                call_id: id,
                namespace: Some(namespace),
                name,
                arguments: raw,
                ..
            } if id == call_id && namespace == "web" && name == "run" => arguments = Some(raw),
            ResponseItem::FunctionCallOutput {
                call_id: Some(id),
                output,
                ..
            } if id == call_id => {
                if let Some(arguments) = arguments {
                    // web.run 的成功响应是内容块，失败才以纯文本返回；持久化不保留 success 标志。
                    let failed = matches!(&output.body, FunctionCallOutputBody::Text(_));
                    return Ok(Some(WebSearchCall {
                        arguments,
                        output: output.body,
                        failed,
                    }));
                }
            }
            _ => {}
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn returns_only_the_matching_web_call_and_keeps_the_original_result() -> anyhow::Result<()>
    {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("rollout.jsonl");
        let output = json!([{"type":"input_text","text":"[{\"query\":\"vite\",\"results\":[]}]"}]);
        let records = [
            json!({"type":"function_call","call_id":"search-1","namespace":"web","name":"run","arguments":"{ \"search_query\": [] }"}),
            json!({"type":"function_call_output","call_id":"other","output":"unrelated"}),
            json!({"type":"function_call_output","call_id":"search-1","output":output}),
        ];
        let jsonl = records
            .into_iter()
            .map(|payload| {
                json!({
                    "timestamp":"2026-12-03T06:59:53Z","type":"response_item","payload":payload
                })
                .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n");
        tokio::fs::write(&file, jsonl).await?;
        let result = find_web_search(&file, "search-1")
            .await?
            .expect("缺少搜索回执");
        assert_eq!(result.arguments, "{ \"search_query\": [] }");
        assert_eq!(serde_json::to_value(result.output)?, output);
        assert!(!result.failed);
        assert!(find_web_search(&file, "other").await?.is_none());
        Ok(())
    }
}

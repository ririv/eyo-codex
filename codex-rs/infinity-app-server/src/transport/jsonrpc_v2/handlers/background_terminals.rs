use crate::transport::jsonrpc_v2::INTERNAL_ERROR_CODE;
use crate::transport::jsonrpc_v2::INVALID_PARAMS_ERROR_CODE;
use crate::transport::jsonrpc_v2::JsonRpcContext;
use codex_app_server_protocol as v2;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_protocol::ThreadId;

async fn thread(
    ctx: &JsonRpcContext,
    thread_id: &str,
) -> Result<std::sync::Arc<codex_core::CodexThread>, JSONRPCErrorError> {
    let thread_id = ThreadId::from_string(thread_id).map_err(|err| JSONRPCErrorError {
        code: INVALID_PARAMS_ERROR_CODE,
        message: format!("Invalid thread id: {err}"),
        data: None,
    })?;
    ctx.thread_manager
        .get_thread(thread_id)
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: err.to_string(),
            data: None,
        })
}

pub async fn list(
    ctx: &JsonRpcContext,
    params: v2::ThreadBackgroundTerminalsListParams,
) -> Result<v2::ThreadBackgroundTerminalsListResponse, JSONRPCErrorError> {
    let thread = thread(ctx, &params.thread_id).await?;
    let terminals = thread
        .list_background_terminals()
        .await
        .into_iter()
        .map(|terminal| v2::ThreadBackgroundTerminal {
            item_id: terminal.item_id,
            process_id: terminal.process_id,
            command: terminal.command,
            cwd: terminal.cwd.into(),
            os_pid: None,
            cpu_percent: None,
            rss_kb: None,
        })
        .collect::<Vec<_>>();

    // 与 app-server 使用相同的进程 ID 游标语义，避免列表变动时按下标翻页漏项。
    let cursor = params
        .cursor
        .map(|cursor| {
            cursor.parse::<i32>().map_err(|err| JSONRPCErrorError {
                code: INVALID_PARAMS_ERROR_CODE,
                message: format!("Invalid background terminal cursor: {err}"),
                data: None,
            })
        })
        .transpose()?;
    let start = cursor
        .map(|cursor| {
            terminals
                .iter()
                .position(|terminal| {
                    terminal
                        .process_id
                        .parse::<i32>()
                        .is_ok_and(|process_id| process_id > cursor)
                })
                .unwrap_or(terminals.len())
        })
        .unwrap_or(0);
    let limit = params.limit.unwrap_or(terminals.len() as u32).max(1) as usize;
    let end = start.saturating_add(limit).min(terminals.len());
    let next_cursor = (end < terminals.len()).then(|| terminals[end - 1].process_id.clone());
    Ok(v2::ThreadBackgroundTerminalsListResponse {
        data: terminals[start..end].to_vec(),
        next_cursor,
    })
}

pub async fn terminate(
    ctx: &JsonRpcContext,
    params: v2::ThreadBackgroundTerminalsTerminateParams,
) -> Result<v2::ThreadBackgroundTerminalsTerminateResponse, JSONRPCErrorError> {
    let process_id = params
        .process_id
        .parse::<i32>()
        .map_err(|err| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Invalid background terminal process id: {err}"),
            data: None,
        })?;
    let thread = thread(ctx, &params.thread_id).await?;
    Ok(v2::ThreadBackgroundTerminalsTerminateResponse {
        terminated: thread.terminate_background_terminal(process_id).await,
    })
}

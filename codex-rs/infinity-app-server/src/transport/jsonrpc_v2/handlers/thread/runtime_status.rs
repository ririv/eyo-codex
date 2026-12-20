//! 会话是否运行取自宿主线程，不能用「已加载」代替「空闲」。

use crate::transport::jsonrpc_v2::JsonRpcContext;
use codex_app_server_protocol::ThreadStatus;
use codex_protocol::ThreadId;
use codex_protocol::protocol::AgentStatus;

pub(super) async fn read_runtime_status(ctx: &JsonRpcContext, thread_id: ThreadId) -> ThreadStatus {
    match ctx.thread_manager.get_thread(thread_id).await {
        Ok(thread) => status_from_agent(thread.agent_status().await),
        Err(_) => ThreadStatus::NotLoaded,
    }
}

fn status_from_agent(status: AgentStatus) -> ThreadStatus {
    match status {
        AgentStatus::Running => ThreadStatus::Active {
            active_flags: vec![],
        },
        // PendingInit 表示已加载但本进程尚未开始任何轮次（例如进程重启后从历史恢复），
        // 不能当作运行中，否则历史里未收尾的轮次会被一直显示为进行中且无法停止。
        AgentStatus::PendingInit
        | AgentStatus::Completed(_)
        | AgentStatus::Interrupted
        | AgentStatus::Errored(_) => ThreadStatus::Idle,
        AgentStatus::Shutdown | AgentStatus::NotFound => ThreadStatus::NotLoaded,
    }
}

#[cfg(test)]
#[path = "runtime_status_tests.rs"]
mod tests;

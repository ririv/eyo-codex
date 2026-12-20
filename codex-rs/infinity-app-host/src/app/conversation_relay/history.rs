use std::time::Duration;

use codex_app_server_protocol::ThreadItemPayload;
use codex_protocol::ThreadId;
use codex_protocol::models::MessagePhase;
use codex_thread_store::{
    ListTurnsParams, SortDirection, StoredThreadItem, StoredTurnItemsView, StoredTurnStatus,
    ThreadStore,
};

fn item_payload(item: &StoredThreadItem) -> Result<ThreadItemPayload, String> {
    serde_json::from_slice(&item.item_json)
        .map_err(|err| format!("无法读取持久化的会话条目：{err}"))
}

/// 等待已投递的轮次，不占用 app-server 的实时事件接收端。
pub(super) async fn wait_for_reply(
    store: &dyn ThreadStore,
    target: ThreadId,
    turn_id: &str,
) -> Result<String, String> {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let page = store
                .list_turns(ListTurnsParams {
                    thread_id: target,
                    include_archived: false,
                    cursor: None,
                    page_size: 5,
                    sort_direction: SortDirection::Desc,
                    items_view: StoredTurnItemsView::Summary,
                })
                .await
                .map_err(|err| format!("无法读取目标会话答复：{err}"))?;
            if let Some(turn) = page.turns.into_iter().find(|turn| turn.turn_id == turn_id) {
                match turn.status {
                    StoredTurnStatus::Completed => {
                        for item in turn.items.iter().rev() {
                            if let ThreadItemPayload::AgentMessage { text, phase, .. } =
                                item_payload(item)?
                                && phase != Some(MessagePhase::Commentary)
                                && !text.trim().is_empty()
                            {
                                return Ok(text);
                            }
                        }
                        return Err("目标会话未返回最终文本答复。".to_owned());
                    }
                    StoredTurnStatus::Failed | StoredTurnStatus::Interrupted => {
                        return Err("目标会话的回复轮次未完成，请打开目标会话查看。".to_owned());
                    }
                    StoredTurnStatus::InProgress => {}
                }
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .map_err(|_| "问题已发送，等待回复超时。请到目标会话查看，不要自动重发。".to_owned())?
}

use codex_core::StateDbHandle;
use codex_protocol::ThreadId;
use codex_state::ThreadMetadata;

// 和 TUI/app-server 保持同一展示语义：只有独立于首条用户消息的标题才暴露为 name。
// 这里不读取旧版 thread name 索引，移动端没有旧版本兼容需求。
pub(crate) async fn thread_title_by_id(
    state_db: Option<&StateDbHandle>,
    thread_id: ThreadId,
) -> Option<String> {
    let state_db = state_db?;
    let metadata = state_db.get_thread(thread_id).await.ok().flatten()?;
    distinct_title(&metadata)
}

fn distinct_title(metadata: &ThreadMetadata) -> Option<String> {
    let title = metadata.title.trim();
    if title.is_empty() || metadata.first_user_message.as_deref().map(str::trim) == Some(title) {
        None
    } else {
        Some(title.to_string())
    }
}

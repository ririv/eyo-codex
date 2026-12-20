//! 跨提供商只清理新运行实例的模型上下文，不改写持久历史。

use codex_core::config::Config;
use codex_extension_api::ThreadLifecycleContributor;
use codex_history::{ResponseItemEnvelope, RolloutItem};
use codex_protocol::ThreadId;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::EventMsg;
use std::borrow::Cow;

pub(crate) struct ProviderHistoryExtension;

impl ThreadLifecycleContributor<Config> for ProviderHistoryExtension {
    fn prepare_model_history<'a>(
        &self,
        config: &Config,
        history: Cow<'a, [RolloutItem]>,
    ) -> Cow<'a, [RolloutItem]> {
        // 存储已提供当前线程或分支来源的规范首部，其它线程首部不能改变归属。
        let owner = history.iter().find_map(|item| match item {
            RolloutItem::SessionMeta(meta) => Some(meta.meta.id),
            _ => None,
        });
        Cow::Owned(prepare_provider_segments(
            history.into_owned(),
            owner,
            &config.model_provider_id,
        ))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProviderHistory {
    Unattributed,
    Same,
    Cross,
}

impl ProviderHistory {
    fn new(source: &str, target: &str) -> Self {
        if source.is_empty() {
            Self::Unattributed
        } else if source == target {
            Self::Same
        } else {
            Self::Cross
        }
    }

    fn prepare_items(self, items: Vec<RolloutItem>) -> Vec<RolloutItem> {
        match self {
            Self::Same | Self::Unattributed => items,
            Self::Cross => prepare_items(items),
        }
    }
}

fn prepare_provider_segments(
    items: Vec<RolloutItem>,
    owner: Option<ThreadId>,
    target: &str,
) -> Vec<RolloutItem> {
    let mut prepared = Vec::with_capacity(items.len());
    let mut segment = Vec::new();
    let mut policy = ProviderHistory::Unattributed;
    for item in items {
        // 只接受所属线程的快照，引用或复制进来的其它线程设置不能改变归属。
        let observed = match &item {
            RolloutItem::SessionMeta(meta) if owner == Some(meta.meta.id) => Some(
                meta.meta
                    .model_provider
                    .as_deref()
                    .map(|source| ProviderHistory::new(source, target))
                    .unwrap_or(ProviderHistory::Unattributed),
            ),
            RolloutItem::EventMsg {
                event: EventMsg::ThreadSettingsApplied(event),
                ..
            } if owner.is_some() && event.thread_id == owner => Some(ProviderHistory::new(
                &event.thread_settings.model_provider_id,
                target,
            )),
            _ => None,
        };
        if let Some(observed) = observed
            && observed != policy
        {
            prepared.extend(policy.prepare_items(std::mem::take(&mut segment)));
            policy = observed;
        }
        segment.push(item);
    }
    prepared.extend(policy.prepare_items(segment));
    prepared
}

fn portable_response(mut response: ResponseItemEnvelope) -> Option<ResponseItemEnvelope> {
    if matches!(
        response.item,
        ResponseItem::Reasoning { .. }
            | ResponseItem::Compaction { .. }
            | ResponseItem::ContextCompaction { .. }
    ) {
        return None;
    }
    response.item.set_id(None);
    Some(response)
}

fn prepare_items(items: Vec<RolloutItem>) -> Vec<RolloutItem> {
    items
        .into_iter()
        .filter_map(|item| match item {
            RolloutItem::ResponseItem(response) => {
                portable_response(response).map(RolloutItem::ResponseItem)
            }
            RolloutItem::Compacted(mut compacted) => {
                if let Some(replacement) = &mut compacted.replacement_history {
                    *replacement = std::mem::take(replacement)
                        .into_iter()
                        .filter_map(portable_response)
                        .collect();
                }
                Some(RolloutItem::Compacted(compacted))
            }
            item => Some(item),
        })
        .collect()
}

#[cfg(test)]
#[path = "provider_history_tests.rs"]
mod tests;

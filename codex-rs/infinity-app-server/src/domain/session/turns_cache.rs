use codex_app_server_protocol::Turn;
use lru::LruCache;
use std::num::NonZeroUsize;
use std::sync::Mutex;

const MAX_CACHED_SESSIONS: usize = 3;
const MAX_TURNS_PER_SESSION: usize = 200;
const MAX_CACHED_ITEMS: usize = 5_000;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CachedThreadTurns {
    pub(crate) turns: Vec<Turn>,
    pub(crate) is_complete: bool,
}

#[derive(Debug)]
struct CacheEntry {
    turns: Vec<Turn>,
    is_complete: bool,
    item_count: usize,
}

#[derive(Debug)]
struct CacheState {
    lru_entries: LruCache<String, CacheEntry>,
    total_item_count: usize,
}

#[derive(Debug)]
pub(crate) struct ThreadTurnsCache {
    state: Mutex<CacheState>,
}

impl ThreadTurnsCache {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(CacheState {
                lru_entries: LruCache::new(
                    NonZeroUsize::new(MAX_CACHED_SESSIONS).unwrap_or(NonZeroUsize::MIN),
                ),
                total_item_count: 0,
            }),
        }
    }

    pub(crate) fn put(&self, thread_id: String, turns: Vec<Turn>) {
        let original_len = turns.len();
        let start = original_len.saturating_sub(MAX_TURNS_PER_SESSION);
        let turns = turns.into_iter().skip(start).collect::<Vec<_>>();
        let item_count = count_turn_items(&turns);
        let is_complete = start == 0;

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.total_item_count += item_count;
        if let Some((_thread_id, evicted)) = state.lru_entries.push(
            thread_id,
            CacheEntry {
                turns,
                is_complete,
                item_count,
            },
        ) {
            state.total_item_count = state.total_item_count.saturating_sub(evicted.item_count);
        }
        evict_items_over_limit(&mut state);
    }

    pub(crate) fn get(&self, thread_id: &str) -> Option<CachedThreadTurns> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .lru_entries
            .get(thread_id)
            .map(|entry| CachedThreadTurns {
                turns: entry.turns.clone(),
                is_complete: entry.is_complete,
            })
    }

    pub(crate) fn remove(&self, thread_id: &str) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = state.lru_entries.pop(thread_id) {
            state.total_item_count = state.total_item_count.saturating_sub(entry.item_count);
        }
    }
}

fn count_turn_items(turns: &[Turn]) -> usize {
    turns.iter().map(|turn| turn.items.len()).sum()
}

fn evict_items_over_limit(state: &mut CacheState) {
    while state.total_item_count > MAX_CACHED_ITEMS {
        let Some((_thread_id, entry)) = state.lru_entries.pop_lru() else {
            return;
        };
        state.total_item_count = state.total_item_count.saturating_sub(entry.item_count);
    }
}

#[cfg(test)]
mod tests {
    use super::ThreadTurnsCache;
    use codex_app_server_protocol::Turn;
    use codex_app_server_protocol::TurnItemsView;
    use codex_app_server_protocol::TurnStatus;
    use pretty_assertions::assert_eq;

    fn turn(id: usize) -> Turn {
        Turn {
            id: format!("turn-{id}"),
            items: Vec::new(),
            root_turn_id: None,
            items_view: TurnItemsView::Full,
            status: TurnStatus::Completed,
            error: None,
            started_at: None,
            completed_at: None,
            duration_ms: None,
        }
    }

    #[test]
    fn evicts_least_recently_used_session() {
        let cache = ThreadTurnsCache::new();
        cache.put("one".to_string(), vec![turn(1)]);
        cache.put("two".to_string(), vec![turn(2)]);
        cache.put("three".to_string(), vec![turn(3)]);
        let _ = cache.get("one");
        cache.put("four".to_string(), vec![turn(4)]);

        assert!(cache.get("two").is_none());
        assert!(cache.get("one").is_some());
        assert!(cache.get("three").is_some());
        assert!(cache.get("four").is_some());
    }

    #[test]
    fn trims_large_session_to_recent_turns() {
        let cache = ThreadTurnsCache::new();
        cache.put("large".to_string(), (0..220).map(turn).collect());

        let cached = cache.get("large").expect("cache entry");
        assert!(!cached.is_complete);
        assert_eq!(cached.turns.len(), 200);
        assert_eq!(
            cached.turns.first().map(|turn| turn.id.as_str()),
            Some("turn-20")
        );
        assert_eq!(
            cached.turns.last().map(|turn| turn.id.as_str()),
            Some("turn-219")
        );
    }
}

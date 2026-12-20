use crate::domain::session::turns_cache::ThreadTurnsCache;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

pub type InstanceId = u64;
pub const PRIMARY_INSTANCE_ID: InstanceId = 0;

pub struct Instance {
    pub id: InstanceId,
    pub(crate) turns_cache: Arc<ThreadTurnsCache>,
}

impl Instance {
    fn new(id: InstanceId) -> Self {
        Self {
            id,
            turns_cache: Arc::new(ThreadTurnsCache::new()),
        }
    }
}

pub struct InstanceRegistry {
    instances: Mutex<HashMap<InstanceId, Arc<Instance>>>,
    next_id: AtomicU64,
}

pub mod runtime;

impl Default for InstanceRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl InstanceRegistry {
    pub fn new() -> Self {
        let mut instances = HashMap::new();
        instances.insert(
            PRIMARY_INSTANCE_ID,
            Arc::new(Instance::new(PRIMARY_INSTANCE_ID)),
        );
        Self {
            instances: Mutex::new(instances),
            next_id: AtomicU64::new(PRIMARY_INSTANCE_ID + 1),
        }
    }

    pub fn primary(&self) -> Arc<Instance> {
        self.get_or_primary(PRIMARY_INSTANCE_ID)
    }

    pub fn get(&self, id: InstanceId) -> Option<Arc<Instance>> {
        let guard = self
            .instances
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(&id).cloned()
    }

    pub fn get_or_primary(&self, id: InstanceId) -> Arc<Instance> {
        let mut guard = self
            .instances
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(found) = guard.get(&id).cloned() {
            return found;
        }
        guard
            .entry(PRIMARY_INSTANCE_ID)
            .or_insert_with(|| Arc::new(Instance::new(PRIMARY_INSTANCE_ID)))
            .clone()
    }

    pub fn instances(&self) -> Vec<Arc<Instance>> {
        let guard = self
            .instances
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.values().cloned().collect()
    }

    pub fn create_instance(&self) -> InstanceId {
        let mut guard = self
            .instances
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            if guard.contains_key(&id) {
                continue;
            }
            guard.insert(id, Arc::new(Instance::new(id)));
            return id;
        }
    }

    pub fn remove_instance(&self, id: InstanceId) -> bool {
        if id == PRIMARY_INSTANCE_ID {
            return false;
        }
        let mut guard = self
            .instances
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(&id).is_some()
    }
}

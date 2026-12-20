//! Converts only structural paths in persisted rollout records.

use codex_state::storage_paths::{StoragePathPolicy, StoredPathKind};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub(crate) fn encode_paths(value: &mut Value, policy: &dyn StoragePathPolicy) {
    visit_paths(value, |kind, path| policy.encode(kind, path));
}

pub fn decode_paths_at(rollout_path: &Path, value: &mut Value) {
    if let Some(policy) = codex_state::storage_paths::storage_path_policy(rollout_path) {
        decode_paths(value, policy.as_ref());
    }
}

pub(crate) fn decode_paths(value: &mut Value, policy: &dyn StoragePathPolicy) {
    visit_paths(value, |kind, path| policy.decode(kind, path));
}

fn visit_paths(value: &mut Value, mut convert: impl FnMut(StoredPathKind, &Path) -> PathBuf) {
    let address = match (value["type"].as_str(), value["payload"]["type"].as_str()) {
        (Some("session_meta" | "turn_context"), _) => "/payload",
        (Some("event_msg"), Some("thread_settings_applied")) => "/payload/thread_settings",
        (Some("event_msg"), Some("session_configured")) => "/payload",
        _ => return,
    };
    let Some(payload) = value.pointer_mut(address) else {
        return;
    };
    if let Some(cwd) = payload.get_mut("cwd") {
        convert_path(cwd, StoredPathKind::WorkingDirectory, &mut convert);
    }
    if let Some(Value::Array(roots)) = payload.get_mut("runtime_workspace_roots") {
        for root in roots {
            convert_path(root, StoredPathKind::WorkingDirectory, &mut convert);
        }
    }
    if let Some(path) = payload.get_mut("rollout_path") {
        convert_path(path, StoredPathKind::Rollout, &mut convert);
    }
}

fn convert_path(
    value: &mut Value,
    kind: StoredPathKind,
    convert: &mut impl FnMut(StoredPathKind, &Path) -> PathBuf,
) {
    if let Some(path) = value.as_str()
        && let Some(converted) = convert(kind, Path::new(path)).to_str()
        && converted != path
    {
        *value = Value::String(converted.to_owned());
    }
}

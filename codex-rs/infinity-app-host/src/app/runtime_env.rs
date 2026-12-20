use crate::app::global_state::GlobalCoreState;
use crate::domain::storage::PersistedEnvVars;
use crate::domain::storage::StorageError;
use log::info;
use serde::Deserialize;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::MAIN_SEPARATOR_STR;

/// Runtime-only proxy setting accepted from a native platform host.
///
/// This key must never enter the persisted user environment. The app UI does
/// not currently expose it; a desktop or mobile host may inject it for the
/// lifetime of the process through `set_runtime_env_json`.
pub const HTTPS_PROXY_ENV_KEY: &str = "HTTPS_PROXY";

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeEnvPlan {
    operations: Vec<RuntimeEnvOperation>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum RuntimeEnvOperation {
    Set { name: String, value: String },
    PrependPath { name: String, entries: Vec<String> },
}

#[derive(Debug, thiserror::Error)]
pub enum RuntimeEnvError {
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error("invalid runtime environment plan: {0}")]
    InvalidPlan(String),
    #[error("environment key `{0}` is managed by the active runtime")]
    RuntimeOwnedKey(String),
}

const WAYLAND_SOCKET_ENV_KEY: &str = "WAYLAND_SOCKET";

pub fn set_user_env_json(
    json_str: &str,
    state: &mut GlobalCoreState,
) -> Result<(), RuntimeEnvError> {
    info!("set_user_env_json called");
    let env_vars = PersistedEnvVars::from_json(json_str)?;
    set_user_env(state, env_vars)
}

/// Applies transient environment values supplied by the native host.
///
/// Values applied here live only in the current process and are never written
/// to `.env`. This is the reserved integration point for future platform
/// networking configuration such as `HTTPS_PROXY`.
pub fn set_runtime_env_json(
    json_str: &str,
    state: &mut GlobalCoreState,
) -> Result<(), RuntimeEnvError> {
    info!("set_runtime_env_json called");
    let plan = RuntimeEnvPlan::from_json(json_str)?;
    {
        let user_env = state
            .user_env
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        plan.validate_user_env(&user_env)?;
    }
    set_runtime_env(state, plan);
    apply_env_if_changed(state);
    Ok(())
}

impl RuntimeEnvPlan {
    fn from_json(json_str: &str) -> Result<Self, RuntimeEnvError> {
        let plan = serde_json::from_str::<Self>(json_str)
            .map_err(|error| RuntimeEnvError::InvalidPlan(error.to_string()))?;
        plan.validate()?;
        Ok(plan)
    }

    fn validate(&self) -> Result<(), RuntimeEnvError> {
        let mut names = HashSet::new();
        for operation in &self.operations {
            let (name, values): (&str, &[String]) = match operation {
                RuntimeEnvOperation::Set { name, value } => (name, std::slice::from_ref(value)),
                RuntimeEnvOperation::PrependPath { name, entries } => {
                    if entries.is_empty() {
                        return Err(RuntimeEnvError::InvalidPlan(format!(
                            "path operation `{name}` has no entries"
                        )));
                    }
                    (name, entries)
                }
            };
            if !is_valid_env_name(name) {
                return Err(RuntimeEnvError::InvalidPlan(format!(
                    "invalid environment key `{name}`"
                )));
            }
            if name == WAYLAND_SOCKET_ENV_KEY {
                return Err(RuntimeEnvError::RuntimeOwnedKey(name.to_string()));
            }
            if !names.insert(name) {
                return Err(RuntimeEnvError::InvalidPlan(format!(
                    "environment key `{name}` is declared more than once"
                )));
            }
            if values.iter().any(|value| value.contains('\0')) {
                return Err(RuntimeEnvError::InvalidPlan(format!(
                    "environment key `{name}` contains NUL"
                )));
            }
        }
        Ok(())
    }

    fn runtime_owned_keys(&self) -> impl Iterator<Item = &str> {
        self.operations
            .iter()
            .filter_map(|operation| match operation {
                RuntimeEnvOperation::Set { name, .. } => Some(name.as_str()),
                RuntimeEnvOperation::PrependPath { .. } => None,
            })
    }

    pub(crate) fn affected_keys(&self) -> HashSet<String> {
        self.operations
            .iter()
            .map(|operation| match operation {
                RuntimeEnvOperation::Set { name, .. }
                | RuntimeEnvOperation::PrependPath { name, .. } => name.clone(),
            })
            .collect()
    }

    fn validate_user_env(&self, env_vars: &HashMap<String, String>) -> Result<(), RuntimeEnvError> {
        if let Some(key) = env_vars
            .keys()
            .find(|key| key.as_str() == WAYLAND_SOCKET_ENV_KEY)
        {
            return Err(RuntimeEnvError::RuntimeOwnedKey(key.clone()));
        }
        if let Some(key) = self
            .runtime_owned_keys()
            .find(|key| env_vars.contains_key(*key))
        {
            return Err(RuntimeEnvError::RuntimeOwnedKey(key.to_string()));
        }
        Ok(())
    }
}

fn is_valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some('_' | 'A'..='Z' | 'a'..='z'))
        && chars.all(|character| matches!(character, '_' | 'A'..='Z' | 'a'..='z' | '0'..='9'))
}

fn set_runtime_env(state: &mut GlobalCoreState, plan: RuntimeEnvPlan) {
    let mut runtime_env = state
        .runtime_env
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *runtime_env = plan;
}

pub(crate) fn validate_user_env(
    state: &GlobalCoreState,
    env_vars: &HashMap<String, String>,
) -> Result<(), RuntimeEnvError> {
    let runtime_env = state
        .runtime_env
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    runtime_env.validate_user_env(env_vars)
}

pub(crate) fn set_user_env(
    state: &mut GlobalCoreState,
    env_vars: PersistedEnvVars,
) -> Result<(), RuntimeEnvError> {
    let env_vars = env_vars.into_hash_map();
    validate_user_env(state, &env_vars)?;
    {
        let mut user_env = state
            .user_env
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        user_env.clear();
        user_env.extend(env_vars);
    }
    apply_env_if_changed(state);
    Ok(())
}

pub(crate) fn apply_env_if_changed(state: &mut GlobalCoreState) {
    let runtime_env = state
        .runtime_env
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let user_env = state
        .user_env
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let merged_env = merge_env(&state.inherited_env, &runtime_env, &user_env);
    drop(runtime_env);
    drop(user_env);

    let mut applied_env = state
        .env_vars
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if *applied_env == merged_env {
        return;
    }

    for key in applied_env
        .keys()
        .filter(|key| !merged_env.contains_key(*key))
    {
        unsafe {
            if let Some(value) = state.inherited_env.get(key) {
                std::env::set_var(key, value);
            } else {
                std::env::remove_var(key);
            }
        }
    }
    for (k, v) in &merged_env {
        info!("Stored env var: {k}");
        // 同步到进程环境，保证 AuthManager 能读取 OPENAI_API_KEY 等标准键。
        unsafe {
            std::env::set_var(k, v);
        }
    }
    *applied_env = merged_env;
    drop(applied_env);

    // 已加载线程及订阅属于上游运行时。环境变更不能重建 manager，否则会丢失
    // 正在运行的会话、审批和外部执行环境。后续请求由上游读取最新配置/进程环境。
    info!("Environment updated; preserving the running app-server.");
}

fn merge_env(
    inherited_env: &HashMap<String, String>,
    runtime_env: &RuntimeEnvPlan,
    user_env: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut merged_env = user_env.clone();
    for operation in &runtime_env.operations {
        match operation {
            RuntimeEnvOperation::Set { name, value } => {
                merged_env.insert(name.clone(), value.clone());
            }
            RuntimeEnvOperation::PrependPath { name, entries } => {
                let inherited = user_env
                    .get(name)
                    .or_else(|| inherited_env.get(name))
                    .map(String::as_str)
                    .unwrap_or_default();
                merged_env.insert(name.clone(), prepend_path(entries, inherited));
            }
        }
    }
    merged_env
}

fn prepend_path(entries: &[String], inherited: &str) -> String {
    let separator = if MAIN_SEPARATOR_STR == "\\" { ';' } else { ':' };
    entries
        .iter()
        .map(String::as_str)
        .chain(inherited.split(separator).filter(|entry| !entry.is_empty()))
        .fold(Vec::<&str>::new(), |mut result, entry| {
            if !result.contains(&entry) {
                result.push(entry);
            }
            result
        })
        .join(&separator.to_string())
}

#[cfg(test)]
mod tests {
    use super::RuntimeEnvError;
    use super::RuntimeEnvOperation;
    use super::RuntimeEnvPlan;
    use super::merge_env;
    use std::collections::HashMap;
    use std::collections::HashSet;

    #[test]
    fn affected_keys_include_fixed_and_prepended_variables() {
        let runtime_env = RuntimeEnvPlan {
            operations: vec![
                RuntimeEnvOperation::Set {
                    name: "PYTHONHOME".to_string(),
                    value: "/runtime/python".to_string(),
                },
                RuntimeEnvOperation::PrependPath {
                    name: "PATH".to_string(),
                    entries: vec!["/runtime/bin".to_string()],
                },
            ],
        };

        assert_eq!(
            runtime_env.affected_keys(),
            HashSet::from(["PATH".to_string(), "PYTHONHOME".to_string()])
        );
    }

    #[test]
    fn fixed_runtime_environment_is_applied_without_touching_user_keys() {
        let runtime_env = RuntimeEnvPlan {
            operations: vec![RuntimeEnvOperation::Set {
                name: "PYTHONHOME".to_string(),
                value: "/runtime/python".to_string(),
            }],
        };
        let user_env = HashMap::from([("API_KEY".to_string(), "user-key".to_string())]);

        let merged = merge_env(&HashMap::new(), &runtime_env, &user_env);

        assert_eq!(
            merged.get("PYTHONHOME").map(String::as_str),
            Some("/runtime/python")
        );
        assert_eq!(merged.get("API_KEY").map(String::as_str), Some("user-key"));
    }

    #[test]
    fn runtime_path_is_prepended_to_user_path() {
        let runtime_env = RuntimeEnvPlan {
            operations: vec![RuntimeEnvOperation::PrependPath {
                name: "PATH".to_string(),
                entries: vec!["/runtime/bin".to_string()],
            }],
        };
        let inherited_env = HashMap::from([("PATH".to_string(), "/usr/bin".to_string())]);
        let user_env =
            HashMap::from([("PATH".to_string(), "/opt/homebrew/bin:/usr/bin".to_string())]);

        let merged = merge_env(&inherited_env, &runtime_env, &user_env);

        assert_eq!(
            merged.get("PATH").map(String::as_str),
            Some("/runtime/bin:/opt/homebrew/bin:/usr/bin")
        );
    }

    #[test]
    fn fixed_runtime_key_rejects_user_value_but_path_key_does_not() {
        let runtime_env = RuntimeEnvPlan {
            operations: vec![
                RuntimeEnvOperation::Set {
                    name: "PYTHONHOME".to_string(),
                    value: "/runtime/python".to_string(),
                },
                RuntimeEnvOperation::PrependPath {
                    name: "PATH".to_string(),
                    entries: vec!["/runtime/bin".to_string()],
                },
            ],
        };

        let fixed_error = runtime_env
            .validate_user_env(&HashMap::from([(
                "PYTHONHOME".to_string(),
                "/user/python".to_string(),
            )]))
            .expect_err("fixed runtime key must be protected");
        assert!(matches!(
            fixed_error,
            RuntimeEnvError::RuntimeOwnedKey(key) if key == "PYTHONHOME"
        ));

        runtime_env
            .validate_user_env(&HashMap::from([(
                "PATH".to_string(),
                "/opt/homebrew/bin".to_string(),
            )]))
            .expect("path contributions must remain composable");
    }

    #[test]
    fn inherited_descriptor_key_is_reserved_from_user_configuration() {
        let runtime_env = RuntimeEnvPlan::default();
        let error = runtime_env
            .validate_user_env(&HashMap::from([(
                "WAYLAND_SOCKET".to_string(),
                "7".to_string(),
            )]))
            .expect_err("inherited descriptor key must be reserved");

        assert!(
            matches!(error, RuntimeEnvError::RuntimeOwnedKey(name) if name == "WAYLAND_SOCKET")
        );
    }

    #[test]
    fn inherited_descriptor_key_is_not_accepted_by_generic_runtime_plan() {
        let error = RuntimeEnvPlan::from_json(
            r#"{"operations":[{"kind":"set","name":"WAYLAND_SOCKET","value":"7"}]}"#,
        )
        .expect_err("inherited descriptor must use its typed provider");

        assert!(
            matches!(error, RuntimeEnvError::RuntimeOwnedKey(name) if name == "WAYLAND_SOCKET")
        );
    }

    #[test]
    fn runtime_plan_rejects_duplicate_ownership() {
        let error = RuntimeEnvPlan::from_json(
            r#"{"operations":[{"kind":"set","name":"PATH","value":"/one"},{"kind":"prepend_path","name":"PATH","entries":["/two"]}]}"#,
        )
        .expect_err("duplicate ownership must be rejected");

        assert!(matches!(error, RuntimeEnvError::InvalidPlan(_)));
    }
}

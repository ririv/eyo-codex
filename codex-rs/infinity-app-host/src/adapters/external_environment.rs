//! Environment isolation shared by host-composed external execution providers.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;

use codex_exec_server::ExecEnvPolicy;
use codex_protocol::config_types::EnvironmentVariablePattern;
use codex_protocol::config_types::ShellEnvironmentPolicy;
use codex_protocol::shell_environment::create_env_from_vars;
use codex_protocol::shell_environment::is_non_inheritable_env_var;

pub(super) fn resolve_external_environment(
    inherited_environment: &HashMap<String, String>,
    required_environment: &HashMap<String, String>,
    policy: Option<&ExecEnvPolicy>,
    overrides: &HashMap<String, String>,
    host_runtime_keys: &HashSet<String>,
) -> BTreeMap<String, String> {
    let selected_external_environment = match policy {
        Some(policy) => create_env_from_vars(
            inherited_environment.clone(),
            &ShellEnvironmentPolicy {
                inherit: policy.inherit.clone(),
                ignore_default_excludes: policy.ignore_default_excludes,
                exclude: policy
                    .exclude
                    .iter()
                    .map(|pattern| EnvironmentVariablePattern::new_case_insensitive(pattern))
                    .collect(),
                r#set: policy.r#set.clone(),
                include_only: policy
                    .include_only
                    .iter()
                    .map(|pattern| EnvironmentVariablePattern::new_case_insensitive(pattern))
                    .collect(),
                use_profile: false,
            },
            None,
        ),
        None => HashMap::new(),
    };
    let mut environment = selected_external_environment;
    environment.extend(overrides.clone());

    for name in host_runtime_keys {
        match required_environment
            .get(name)
            .or_else(|| inherited_environment.get(name))
        {
            Some(value) => {
                environment.insert(name.clone(), value.clone());
            }
            None => {
                environment.remove(name);
            }
        }
    }

    environment.extend(required_environment.clone());

    environment.retain(|name, _| !is_non_inheritable_env_var(name));
    environment.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use codex_protocol::config_types::ShellEnvironmentPolicyInherit;

    #[test]
    fn isolates_host_runtime_values_from_external_environment() {
        let external = HashMap::from([
            ("PATH".to_string(), "/external/bin".to_string()),
            ("HOME".to_string(), "/external/home".to_string()),
        ]);
        let policy = ExecEnvPolicy {
            inherit: ShellEnvironmentPolicyInherit::All,
            ignore_default_excludes: true,
            exclude: Vec::new(),
            r#set: HashMap::new(),
            include_only: Vec::new(),
        };
        let overrides = HashMap::from([
            ("PATH".to_string(), "/host/runtime:/system/bin".to_string()),
            ("PYTHONHOME".to_string(), "/host/python".to_string()),
            ("CODEX_THREAD_ID".to_string(), "thread-1".to_string()),
        ]);
        let host_runtime_keys = HashSet::from(["PATH".to_string(), "PYTHONHOME".to_string()]);

        let environment = resolve_external_environment(
            &external,
            &HashMap::new(),
            Some(&policy),
            &overrides,
            &host_runtime_keys,
        );

        assert_eq!(
            environment.get("PATH").map(String::as_str),
            Some("/external/bin")
        );
        assert_eq!(
            environment.get("HOME").map(String::as_str),
            Some("/external/home")
        );
        assert_eq!(
            environment.get("CODEX_THREAD_ID").map(String::as_str),
            Some("thread-1")
        );
        assert!(!environment.contains_key("PYTHONHOME"));
    }

    #[test]
    fn preserves_provider_contract_with_a_restrictive_policy() {
        let external = HashMap::from([
            ("PATH".to_string(), "/external/bin".to_string()),
            ("HOME".to_string(), "/external/home".to_string()),
            ("PREFIX".to_string(), "/external".to_string()),
        ]);
        let policy = ExecEnvPolicy {
            inherit: ShellEnvironmentPolicyInherit::None,
            ignore_default_excludes: true,
            exclude: Vec::new(),
            r#set: HashMap::new(),
            include_only: Vec::new(),
        };
        let overrides = HashMap::from([
            ("PATH".to_string(), "/host/runtime:/system/bin".to_string()),
            ("PYTHONHOME".to_string(), "/host/python".to_string()),
        ]);
        let host_runtime_keys = HashSet::from(["PATH".to_string(), "PYTHONHOME".to_string()]);

        let environment = resolve_external_environment(
            &HashMap::new(),
            &external,
            Some(&policy),
            &overrides,
            &host_runtime_keys,
        );

        assert_eq!(
            environment.get("PATH").map(String::as_str),
            Some("/external/bin")
        );
        assert_eq!(
            environment.get("HOME").map(String::as_str),
            Some("/external/home")
        );
        assert_eq!(
            environment.get("PREFIX").map(String::as_str),
            Some("/external")
        );
        assert!(!environment.contains_key("PYTHONHOME"));
    }

    #[test]
    fn restrictive_policy_only_translates_conflicting_inherited_runtime_keys() {
        let external = HashMap::from([
            ("PATH".to_string(), "/external/bin".to_string()),
            ("SECRET".to_string(), "external-secret".to_string()),
        ]);
        let policy = ExecEnvPolicy {
            inherit: ShellEnvironmentPolicyInherit::None,
            ignore_default_excludes: true,
            exclude: Vec::new(),
            r#set: HashMap::new(),
            include_only: Vec::new(),
        };
        let overrides = HashMap::from([
            ("PATH".to_string(), "/host/runtime:/system/bin".to_string()),
            ("PYTHONHOME".to_string(), "/host/python".to_string()),
        ]);
        let host_runtime_keys = HashSet::from(["PATH".to_string(), "PYTHONHOME".to_string()]);

        let environment = resolve_external_environment(
            &external,
            &HashMap::new(),
            Some(&policy),
            &overrides,
            &host_runtime_keys,
        );

        assert_eq!(
            environment.get("PATH").map(String::as_str),
            Some("/external/bin")
        );
        assert!(!environment.contains_key("PYTHONHOME"));
        assert!(!environment.contains_key("SECRET"));
    }
}

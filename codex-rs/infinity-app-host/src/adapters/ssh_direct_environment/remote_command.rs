//! Validation and POSIX shell serialization for remote commands.

use std::collections::HashMap;

use super::path::remote_path;
use super::protocol_error;
use crate::adapters::external_environment::resolve_external_environment;
use codex_exec_server::ExecParams;
use codex_exec_server::ExecServerError;

pub(super) fn validate_exec_params(params: &ExecParams) -> Result<(), ExecServerError> {
    if params.argv.is_empty() {
        return Err(protocol_error("远端命令参数不能为空"));
    }
    if params.sandbox.as_ref().is_some_and(|sandbox| {
        sandbox.should_read_from_sandbox()
            || sandbox.should_write_into_sandbox()
            || sandbox.windows_sandbox_is_requested()
    }) {
        return Err(protocol_error("直接 SSH 模式不支持远端文件系统沙箱"));
    }
    if params.enforce_managed_network
        || params.managed_network.is_some()
        || params.network_proxy.is_some()
    {
        return Err(protocol_error("直接 SSH 模式不支持托管网络代理"));
    }
    if params.shell_snapshot.is_some() {
        return Err(protocol_error("直接 SSH 模式不支持 shell snapshot"));
    }
    if params.arg0.is_some() {
        return Err(protocol_error("直接 SSH 模式不支持自定义 argv0"));
    }
    Ok(())
}

pub(super) fn build_remote_command(
    params: &ExecParams,
    remote_environment: &HashMap<String, String>,
) -> Result<String, ExecServerError> {
    let cwd = remote_path(&params.cwd).map_err(|error| protocol_error(error.to_string()))?;
    let env = resolve_external_environment(
        remote_environment,
        &HashMap::new(),
        params.env_policy.as_ref(),
        &params.env,
        &std::collections::HashSet::new(),
    );
    // SSH 是外部主机边界。不能让本机 RuntimeEnvPlan 或本轮显式环境覆盖
    // 远端 shell 的身份变量，否则 Android 的 HOME/TMPDIR/PATH 会泄漏到 Mac。
    let env = restore_remote_identity_environment(env, remote_environment);
    for key in env.keys() {
        if !is_shell_environment_key(key) {
            return Err(protocol_error(format!("非法的远端环境变量名：{key}")));
        }
    }
    let env = env
        .into_iter()
        .map(|(key, value)| format!("{key}={}", shell_quote(&value)))
        .collect::<Vec<_>>()
        .join(" ");
    let argv = params
        .argv
        .iter()
        .map(|argument| shell_quote(argument))
        .collect::<Vec<_>>()
        .join(" ");
    let environment_prefix = if env.is_empty() {
        "env -i ".to_string()
    } else {
        format!("env -i {env} ")
    };
    Ok(format!(
        "cd -- {} && exec {environment_prefix}{argv}",
        shell_quote(&cwd)
    ))
}

fn restore_remote_identity_environment(
    mut environment: std::collections::BTreeMap<String, String>,
    remote_environment: &HashMap<String, String>,
) -> std::collections::BTreeMap<String, String> {
    for name in ["HOME", "TMPDIR", "PATH", "SHELL", "USER", "LOGNAME"] {
        match remote_environment.get(name) {
            Some(value) => {
                environment.insert(name.to_string(), value.clone());
            }
            None => {
                environment.remove(name);
            }
        }
    }
    environment
}

pub(super) fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

pub(super) fn is_shell_environment_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    matches!(bytes.next(), Some(b'a'..=b'z' | b'A'..=b'Z' | b'_'))
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use codex_exec_server::ExecEnvPolicy;
    use codex_protocol::config_types::ShellEnvironmentPolicyInherit;
    use std::collections::HashSet;

    #[test]
    fn quotes_shell_arguments_without_losing_data() {
        assert_eq!(shell_quote("a'b c"), "'a'\"'\"'b c'");
    }

    #[test]
    fn accepts_only_portable_environment_variable_names() {
        assert!(is_shell_environment_key("PATH"));
        assert!(is_shell_environment_key("_TOKEN_2"));
        assert!(!is_shell_environment_key("2TOKEN"));
        assert!(!is_shell_environment_key("A-B"));
    }

    #[test]
    fn applies_codex_environment_policy_to_remote_values() {
        let remote = HashMap::from([
            ("PATH".to_string(), "/remote/bin".to_string()),
            ("REMOTE_SECRET".to_string(), "hidden".to_string()),
            ("LANG".to_string(), "zh_CN.UTF-8".to_string()),
        ]);
        let policy = ExecEnvPolicy {
            inherit: ShellEnvironmentPolicyInherit::All,
            ignore_default_excludes: false,
            exclude: vec!["LANG".to_string()],
            r#set: HashMap::from([("EXPLICIT".to_string(), "yes".to_string())]),
            include_only: Vec::new(),
        };
        let overrides = HashMap::from([("TURN".to_string(), "current".to_string())]);

        let environment = resolve_external_environment(
            &remote,
            &HashMap::new(),
            Some(&policy),
            &overrides,
            &HashSet::new(),
        );
        assert_eq!(
            environment.get("PATH").map(String::as_str),
            Some("/remote/bin")
        );
        assert_eq!(environment.get("EXPLICIT").map(String::as_str), Some("yes"));
        assert_eq!(environment.get("TURN").map(String::as_str), Some("current"));
        assert!(!environment.contains_key("REMOTE_SECRET"));
        assert!(!environment.contains_key("LANG"));
    }

    #[test]
    fn keeps_remote_identity_variables_when_local_runtime_values_are_present() {
        let remote = HashMap::from([
            ("HOME".to_string(), "/home/tester".to_string()),
            ("TMPDIR".to_string(), "/var/folders/remote".to_string()),
            ("PATH".to_string(), "/usr/bin:/bin".to_string()),
        ]);
        let local_runtime = HashMap::from([
            (
                "HOME".to_string(),
                "/data/user/0/com.ririv.infinity/files".to_string(),
            ),
            (
                "TMPDIR".to_string(),
                "/data/user/0/com.ririv.infinity/cache".to_string(),
            ),
            (
                "PATH".to_string(),
                "/data/user/0/com.ririv.infinity/runtime/bin".to_string(),
            ),
        ]);

        let environment = resolve_external_environment(
            &remote,
            &HashMap::new(),
            None,
            &local_runtime,
            &HashSet::new(),
        );
        let environment = restore_remote_identity_environment(environment, &remote);

        assert_eq!(
            environment.get("HOME").map(String::as_str),
            Some("/home/tester")
        );
        assert_eq!(
            environment.get("TMPDIR").map(String::as_str),
            Some("/var/folders/remote")
        );
        assert_eq!(
            environment.get("PATH").map(String::as_str),
            Some("/usr/bin:/bin")
        );
    }

    #[test]
    fn removes_local_identity_variables_missing_on_remote() {
        let local_runtime = HashMap::from([
            ("USER".to_string(), "android".to_string()),
            ("LOGNAME".to_string(), "android".to_string()),
        ]);

        let environment = resolve_external_environment(
            &HashMap::new(),
            &HashMap::new(),
            None,
            &local_runtime,
            &HashSet::new(),
        );
        let environment = restore_remote_identity_environment(environment, &HashMap::new());

        assert!(!environment.contains_key("USER"));
        assert!(!environment.contains_key("LOGNAME"));
    }
}

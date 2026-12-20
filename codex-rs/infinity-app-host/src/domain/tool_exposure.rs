const APP_PLUGIN_TOOL_NAMESPACE: &str = "app_plugin";

/// 应用 Infinity 自有的工具暴露策略。
///
/// `app_plugin` 的工具定义和处理器由 app-ui 在运行时注册，这里不定义工具。
/// 将该命名空间标记为仅直接暴露，是为了禁止 Code Mode 把插件管理调用包进
/// `exec`。这样审批、会话展示和历史持久化都能保留 `app_plugin.run` 等工具的
/// 明确身份，而不是只留下外层的 `node_repl` 记录。
pub(crate) fn apply(config: &mut codex_core::config::Config) {
    append_unique_namespace(
        &mut config.code_mode.direct_only_tool_namespaces,
        APP_PLUGIN_TOOL_NAMESPACE,
    );
}

fn append_unique_namespace(namespaces: &mut Vec<String>, namespace: &str) {
    if !namespaces.iter().any(|existing| existing == namespace) {
        namespaces.push(namespace.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::APP_PLUGIN_TOOL_NAMESPACE;
    use super::append_unique_namespace;

    #[test]
    fn app_plugin_namespace_is_appended_without_overwriting_existing_namespaces() {
        let mut namespaces = vec!["existing".to_string()];

        append_unique_namespace(&mut namespaces, APP_PLUGIN_TOOL_NAMESPACE);

        assert_eq!(namespaces, vec!["existing", APP_PLUGIN_TOOL_NAMESPACE]);
    }

    #[test]
    fn app_plugin_namespace_is_not_duplicated() {
        let mut namespaces = vec![APP_PLUGIN_TOOL_NAMESPACE.to_string()];

        append_unique_namespace(&mut namespaces, APP_PLUGIN_TOOL_NAMESPACE);

        assert_eq!(namespaces, vec![APP_PLUGIN_TOOL_NAMESPACE]);
    }
}

use codex_core::config::Config;
use codex_features::Feature;

/// 应用 Infinity 主机固定执行的 Codex 配置策略。
pub fn apply(config: &mut Config) {
    let _ = config.features.disable(Feature::Apps);
    config.include_apps_instructions = false;
}

#[cfg(test)]
mod tests {
    use super::apply;
    use codex_core::config::ConfigBuilder;
    use codex_features::Feature;

    #[tokio::test]
    async fn disables_apps_and_their_prompt_instructions() -> anyhow::Result<()> {
        let codex_home = tempfile::tempdir()?;
        let mut config = ConfigBuilder::default()
            .codex_home(codex_home.path().to_path_buf())
            .build()
            .await?;

        assert!(config.features.enabled(Feature::Apps));
        assert!(config.include_apps_instructions);

        apply(&mut config);

        assert!(!config.features.enabled(Feature::Apps));
        assert!(!config.features.apps_enabled_for_auth(true));
        assert!(!config.features.plugin_recommendations_enabled());
        assert!(!config.include_apps_instructions);
        Ok(())
    }
}

/// Returns the host policy applied to startup and every upstream config reload.
pub fn cli_overrides() -> Vec<String> {
    [
        "features.apps=false",
        "include_apps_instructions=false",
        // plugin/list 会合并远程目录的所有页；只保留本机读取的插件市场。
        "features.remote_plugin=false",
        "features.recommended_plugins=false",
        "features.tool_suggest=false",
        "features.multi_agent_v2=true",
        "cloud.skills.enabled=false",
        "analytics.enabled=false",
        "feedback.enabled=false",
        "otel.exporter=\"none\"",
        "otel.trace_exporter=\"none\"",
        "otel.metrics_exporter=\"none\"",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

#[cfg(test)]
mod tests {
    use codex_core::config::ConfigBuilder;
    use codex_features::Feature;

    #[tokio::test]
    async fn keeps_local_plugin_catalogs_enabled() -> anyhow::Result<()> {
        let codex_home = tempfile::tempdir()?;
        let config = ConfigBuilder::default()
            .codex_home(codex_home.path().to_path_buf())
            .build()
            .await?;

        assert!(config.features.enabled(Feature::Apps));
        assert!(config.include_apps_instructions);

        let config = ConfigBuilder::default()
            .codex_home(codex_home.path().to_owned())
            .cli_overrides(
                codex_utils_cli::CliConfigOverrides {
                    raw_overrides: super::cli_overrides(),
                }
                .parse_overrides()
                .map_err(anyhow::Error::msg)?,
            )
            .build()
            .await?;

        assert!(!config.features.enabled(Feature::Apps));
        assert!(!config.features.apps_enabled_for_auth(true));
        assert!(!config.features.plugin_recommendations_enabled());
        assert!(!config.include_apps_instructions);
        assert!(config.features.enabled(Feature::Plugins));
        assert!(!config.features.enabled(Feature::RemotePlugin));
        assert!(!config.cloud_skill_enabled);
        assert_eq!(config.analytics_enabled, Some(false));
        assert!(!config.feedback_enabled);
        assert_eq!(
            config.otel.metrics_exporter,
            codex_config::types::OtelExporterKind::None
        );
        // 关闭产品云服务不等于关闭本机模型调用、MCP 或本地 skills。
        assert_eq!(config.model_provider_id, "openai");
        assert!(config.include_skill_instructions);
        Ok(())
    }

    #[tokio::test]
    async fn cli_policy_survives_config_reload_and_user_opt_in() -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        std::fs::write(
            home.path().join("config.toml"),
            r#"
[features]
apps = true
plugins = false
remote_plugin = true
multi_agent_v2 = false
[analytics]
enabled = true
[feedback]
enabled = true
[cloud.skills]
enabled = true
[otel]
exporter = "statsig"
metrics_exporter = "statsig"
"#,
        )?;
        for _ in 0..2 {
            let config = ConfigBuilder::default()
                .codex_home(home.path().to_owned())
                .cli_overrides(
                    codex_utils_cli::CliConfigOverrides {
                        raw_overrides: super::cli_overrides(),
                    }
                    .parse_overrides()
                    .map_err(anyhow::Error::msg)?,
                )
                .build()
                .await?;
            assert!(!config.features.enabled(Feature::Apps));
            assert!(!config.features.enabled(Feature::Plugins));
            assert!(!config.features.enabled(Feature::RemotePlugin));
            assert!(config.features.enabled(Feature::MultiAgentV2));
            assert!(!config.cloud_skill_enabled);
            assert_eq!(config.analytics_enabled, Some(false));
            assert!(!config.feedback_enabled);
            assert_eq!(
                config.otel.exporter,
                codex_config::types::OtelExporterKind::None
            );
            assert_eq!(
                config.otel.trace_exporter,
                codex_config::types::OtelExporterKind::None
            );
            assert_eq!(
                config.otel.metrics_exporter,
                codex_config::types::OtelExporterKind::None
            );
        }
        Ok(())
    }
}

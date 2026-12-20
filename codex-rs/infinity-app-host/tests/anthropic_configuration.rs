use codex_core::config::Config;
use tempfile::TempDir;

#[tokio::test]
async fn anthropic_messages_provider_requires_model_catalog() -> std::io::Result<()> {
    let codex_home = TempDir::new()?;
    let cfg = toml::from_str::<toml::Table>(
        r#"
model = "claude-compatible-model"
model_provider = "anthropic-custom"

[model_providers.anthropic-custom]
name = "Anthropic custom"
base_url = "https://example.com/anthropic"
wire_api = "anthropic_messages"
requires_openai_auth = false
"#,
    )
    .expect("Anthropic Messages 配置应当可以反序列化");

    let err = Config::load_default_with_cli_overrides_for_codex_home(
        codex_home.path().to_path_buf(),
        cfg.into_iter().collect(),
    )
    .await
    .expect_err("缺少模型目录时必须显式失败");

    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    assert_eq!(
        err.to_string(),
        "Model provider `anthropic-custom` uses Anthropic Messages and requires `model_catalog_json`"
    );
    Ok(())
}

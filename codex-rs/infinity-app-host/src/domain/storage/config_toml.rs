use crate::domain::storage::StorageError;
use std::fs;
use std::path::Path;

const CONFIG_TOML_NAME: &str = "config.toml";

pub fn read_config_toml_text_from_codex_home(codex_home: &Path) -> String {
    let config_path = codex_home.join(CONFIG_TOML_NAME);
    match fs::read_to_string(config_path) {
        Ok(value) => value,
        Err(_) => "# config.toml not found\n# Create your configuration here\n".to_string(),
    }
}

pub fn read_config_toml_struct_from_codex_home(
    codex_home: &Path,
) -> Result<codex_config::config_toml::ConfigToml, StorageError> {
    let config_path = codex_home.join(CONFIG_TOML_NAME);
    let contents = match fs::read_to_string(config_path) {
        Ok(value) => value,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(codex_config::config_toml::ConfigToml::default());
        }
        Err(error) => return Err(error.into()),
    };
    toml::from_str(&contents).map_err(StorageError::from)
}

pub fn write_config_toml_text_to_codex_home(
    codex_home: &Path,
    content: &str,
) -> Result<(), StorageError> {
    ensure_dir(codex_home)?;
    let config_path = codex_home.join(CONFIG_TOML_NAME);
    fs::write(config_path, content).map_err(StorageError::from)
}

pub fn write_config_toml_struct_to_codex_home(
    codex_home: &Path,
    config: &codex_config::config_toml::ConfigToml,
) -> Result<(), StorageError> {
    let toml = toml::to_string_pretty(config).map_err(StorageError::from)?;
    write_config_toml_text_to_codex_home(codex_home, toml.as_str())
}

pub fn write_config_toml_json_to_codex_home(
    codex_home: &Path,
    json: &serde_json::Value,
) -> Result<(), StorageError> {
    let toml_value = toml::Value::try_from(json.clone()).map_err(StorageError::from)?;
    let toml = toml::to_string_pretty(&toml_value).map_err(StorageError::from)?;
    write_config_toml_text_to_codex_home(codex_home, toml.as_str())
}

fn ensure_dir(codex_home: &Path) -> Result<(), StorageError> {
    if codex_home.exists() {
        return Ok(());
    }
    fs::create_dir_all(codex_home).map_err(StorageError::from)
}

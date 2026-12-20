mod config_toml;
mod env;
mod model_connections;

use std::io::Write;
use std::path::Path;

fn write_atomic(directory: &Path, name: &str, content: &[u8]) -> Result<(), StorageError> {
    std::fs::create_dir_all(directory)?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(content)?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(directory.join(name))
        .map_err(|error| error.error)?;
    Ok(())
}

#[derive(Debug)]
pub enum StorageError {
    Io(std::io::Error),
    Json(serde_json::Error),
    TomlDe(toml::de::Error),
    TomlSer(toml::ser::Error),
    NonPersistentEnvKey(String),
    InvalidEnvName,
    InvalidEnvValue(String),
    InvalidDotenv,
    DuplicateEnvKey(String),
    DotenvRoundTrip,
}

impl std::fmt::Display for StorageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::Json(err) => write!(f, "JSON error: {err}"),
            Self::TomlDe(err) => write!(f, "TOML parse error: {err}"),
            Self::TomlSer(err) => write!(f, "TOML serialize error: {err}"),
            Self::NonPersistentEnvKey(key) => {
                write!(f, "environment key `{key}` has no persisted representation")
            }
            Self::InvalidEnvName => write!(f, "环境变量名无效"),
            Self::InvalidEnvValue(key) => write!(f, "环境变量 `{key}` 的值无效"),
            Self::InvalidDotenv => write!(f, ".env 格式无效"),
            Self::DuplicateEnvKey(key) => write!(f, ".env 中重复定义了 `{key}`"),
            Self::DotenvRoundTrip => write!(f, ".env 写入校验失败，配置未替换"),
        }
    }
}

impl std::error::Error for StorageError {}

impl From<std::io::Error> for StorageError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<serde_json::Error> for StorageError {
    fn from(err: serde_json::Error) -> Self {
        Self::Json(err)
    }
}

impl From<toml::de::Error> for StorageError {
    fn from(err: toml::de::Error) -> Self {
        Self::TomlDe(err)
    }
}

impl From<toml::ser::Error> for StorageError {
    fn from(err: toml::ser::Error) -> Self {
        Self::TomlSer(err)
    }
}

pub use config_toml::read_config_toml_struct_from_codex_home;
pub use config_toml::read_config_toml_text_from_codex_home;
pub use config_toml::write_config_toml_json_to_codex_home;
pub use config_toml::write_config_toml_struct_to_codex_home;
pub use config_toml::write_config_toml_text_to_codex_home;
pub use env::PersistedEnvVars;
pub use env::read_env_vars;
pub use env::write_env_vars;
pub(crate) use model_connections::ModelConnections;

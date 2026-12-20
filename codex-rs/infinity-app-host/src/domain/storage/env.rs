use crate::domain::storage::StorageError;
use serde::Serialize;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::Path;

const ENV_VARS_NAME: &str = ".env";
const NON_PERSISTENT_KEYS: [&str; 2] = ["THEME", "HTTPS_PROXY"];

/// Environment values whose lifetime is explicitly tied to `.env`.
///
/// The inner map is private so runtime-only and browser-owned values cannot be
/// represented after the storage boundary has been crossed.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(transparent)]
pub struct PersistedEnvVars(BTreeMap<String, String>);

impl PersistedEnvVars {
    pub fn from_json(json: &str) -> Result<Self, StorageError> {
        let values = serde_json::from_str::<BTreeMap<String, String>>(json)?;
        Self::try_from(values)
    }

    pub fn as_map(&self) -> &BTreeMap<String, String> {
        &self.0
    }

    pub fn into_hash_map(self) -> HashMap<String, String> {
        self.0.into_iter().collect()
    }
}

impl TryFrom<BTreeMap<String, String>> for PersistedEnvVars {
    type Error = StorageError;

    fn try_from(values: BTreeMap<String, String>) -> Result<Self, Self::Error> {
        for (key, value) in &values {
            let mut chars = key.bytes();
            if !chars
                .next()
                .is_some_and(|byte| byte == b'_' || byte.is_ascii_alphabetic())
                || !chars.all(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
            {
                return Err(StorageError::InvalidEnvName);
            }
            if value.contains('\0') {
                return Err(StorageError::InvalidEnvValue(key.clone()));
            }
        }
        if let Some(key) = NON_PERSISTENT_KEYS
            .into_iter()
            .find(|key| values.contains_key(*key))
        {
            return Err(StorageError::NonPersistentEnvKey(key.to_string()));
        }
        Ok(Self(values))
    }
}

pub fn read_env_vars(codex_home: &Path) -> Result<PersistedEnvVars, StorageError> {
    match fs::File::open(codex_home.join(ENV_VARS_NAME)) {
        Ok(file) => parse_dotenv(file),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(PersistedEnvVars::default())
        }
        Err(error) => Err(error.into()),
    }
}

pub fn write_env_vars(codex_home: &Path, env: &PersistedEnvVars) -> Result<(), StorageError> {
    let content = encode_dotenv(env);
    if parse_dotenv(content.as_bytes())?.as_map() != env.as_map() {
        return Err(StorageError::DotenvRoundTrip);
    }
    super::write_atomic(codex_home, ENV_VARS_NAME, content.as_bytes())
}

fn parse_dotenv(source: impl Read) -> Result<PersistedEnvVars, StorageError> {
    let mut values = BTreeMap::new();
    for pair in dotenvy::from_read_iter(source) {
        // dotenvy 的行解析错误可能包含密钥原文，不能直接返回给日志或界面。
        let (key, value) = pair.map_err(|error| match error {
            dotenvy::Error::Io(error) => StorageError::Io(error),
            _ => StorageError::InvalidDotenv,
        })?;
        if values.insert(key.clone(), value).is_some() {
            return Err(StorageError::DuplicateEnvKey(key));
        }
    }
    PersistedEnvVars::try_from(values)
}

fn encode_dotenv(env: &PersistedEnvVars) -> String {
    let mut content = String::new();
    for (key, value) in env.as_map() {
        content.push_str(key);
        content.push_str("=\"");
        for ch in value.chars() {
            match ch {
                '\\' | '"' | '$' => {
                    content.push('\\');
                    content.push(ch);
                }
                '\n' => content.push_str("\\n"),
                other => content.push(other),
            }
        }
        content.push_str("\"\n");
    }
    content
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persisted_environment_accepts_model_configuration() {
        let env =
            PersistedEnvVars::from_json(r#"{"LLM_PROVIDER":"openai","OPENAI_API_KEY":"secret"}"#)
                .expect("model configuration should be persistable");

        assert_eq!(
            env.as_map().get("LLM_PROVIDER").map(String::as_str),
            Some("openai")
        );
    }

    #[test]
    fn dotenv_round_trips_literal_values_and_replaces_the_file() -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        let first = PersistedEnvVars::try_from(BTreeMap::from([
            (
                "DEEPSEEK_API_KEY".into(),
                " a'\"$GHOST${GHOST}#=\\字\nnext\r\t ".into(),
            ),
            ("CUSTOM_API_KEY".into(), String::new()),
        ]))?;
        write_env_vars(home.path(), &first)?;
        assert_eq!(read_env_vars(home.path())?.as_map(), first.as_map());
        let second = PersistedEnvVars::try_from(BTreeMap::from([(
            "CUSTOM_API_KEY".into(),
            "new-key".into(),
        )]))?;
        write_env_vars(home.path(), &second)?;
        assert_eq!(read_env_vars(home.path())?.as_map(), second.as_map());
        Ok(())
    }

    #[test]
    fn invalid_dotenv_does_not_disclose_the_unparsed_value() -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        let file = home.path().join(".env");
        fs::write(&file, "CUSTOM_API_KEY=\"unclosed-test-key")?;
        let error = read_env_vars(home.path()).unwrap_err();
        assert!(matches!(error, StorageError::InvalidDotenv));
        assert!(!error.to_string().contains("unclosed-test-key"));
        assert_eq!(
            fs::read_to_string(file)?,
            "CUSTOM_API_KEY=\"unclosed-test-key"
        );
        Ok(())
    }
}

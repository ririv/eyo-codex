pub(crate) mod replay;
mod runner;
pub(crate) mod titles;
pub(crate) mod turns_cache;
pub(crate) mod turns_pagination;

use std::collections::HashMap;
use std::path::PathBuf;
use toml::Value as TomlValue;

pub use runner::resume_session;
pub use runner::resume_session_from_config;
pub use runner::resume_session_from_initial_history;
pub use runner::start_session;

#[derive(Debug)]
pub enum SessionError {
    ConfigBuild(String),
    ThreadStart(String),
    ThreadResume(String),
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConfigBuild(err) => write!(f, "{err}"),
            Self::ThreadStart(err) => write!(f, "{err}"),
            Self::ThreadResume(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for SessionError {}

pub trait SessionCallback: Send + Sync {
    fn on_event(
        &self,
        thread_id: codex_protocol::ThreadId,
        event: codex_protocol::protocol::Event,
        from_replay: bool,
    );

    fn on_replay_snapshot(
        &self,
        _thread_id: codex_protocol::ThreadId,
        _snapshot: &replay::ThreadEventSnapshot,
    ) {
    }
}

pub struct SessionConfig {
    pub codex_home: PathBuf,
    pub env_vars: HashMap<String, String>,
    pub work_dir_str: String,
    pub config_overrides: Vec<(String, TomlValue)>,
    pub harness_overrides: codex_core::config::ConfigOverrides,
}

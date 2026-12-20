use crate::domain::android_private_path;
use crate::domain::session;
use crate::domain::session_options::SessionOptions;
use codex_core::ThreadManager;
use codex_history::InitialHistory;
use codex_protocol::ThreadId;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use tokio::runtime::Handle;

pub struct InstanceRuntime {
    thread_manager: Arc<ThreadManager>,
    auth_manager: Arc<codex_login::AuthManager>,
    rt_handle: Handle,
    env_vars: Arc<Mutex<HashMap<String, String>>>,
    codex_home: PathBuf,
}

impl InstanceRuntime {
    pub fn from_parts(
        thread_manager: Arc<ThreadManager>,
        auth_manager: Arc<codex_login::AuthManager>,
        rt_handle: Handle,
        env_vars: Arc<Mutex<HashMap<String, String>>>,
        codex_home: PathBuf,
        _instance: Arc<crate::instance::Instance>,
    ) -> Self {
        Self {
            thread_manager,
            auth_manager,
            rt_handle,
            env_vars,
            codex_home,
        }
    }

    pub async fn start_session(
        &self,
        work_dir: PathBuf,
        options: SessionOptions,
        callback: Arc<dyn session::SessionCallback>,
    ) -> Result<ThreadId, session::SessionError> {
        let work_dir = android_private_path::normalize_for_current_app(
            work_dir.as_path(),
            self.codex_home.as_path(),
        );
        let SessionOptions {
            config_overrides,
            harness_overrides,
            dynamic_tools,
            history_mode,
            extra: _,
        } = options;
        let cli_kv_overrides = SessionOptions::parse_config_overrides(config_overrides)
            .map_err(session::SessionError::ConfigBuild)?;
        let harness_overrides =
            SessionOptions::resolve_harness_overrides(harness_overrides, &work_dir);
        let env_vars = self
            .env_vars
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        let session_config = session::SessionConfig {
            codex_home: self.codex_home.clone(),
            env_vars,
            work_dir_str: work_dir.to_string_lossy().to_string(),
            config_overrides: cli_kv_overrides,
            harness_overrides,
        };

        let session_handle = self.rt_handle.clone();
        let thread_id = session::start_session(
            self.thread_manager.clone(),
            self.auth_manager.clone(),
            session_config,
            dynamic_tools,
            history_mode,
            callback,
            session_handle,
        )
        .await?;

        Ok(thread_id)
    }

    pub async fn resume_session(
        &self,
        session_path: String,
        work_dir: PathBuf,
        options: SessionOptions,
        callback: Arc<dyn session::SessionCallback>,
    ) -> Result<ThreadId, session::SessionError> {
        let work_dir = android_private_path::normalize_for_current_app(
            work_dir.as_path(),
            self.codex_home.as_path(),
        );
        let SessionOptions {
            config_overrides,
            harness_overrides,
            extra: _,
            ..
        } = options;
        let cli_kv_overrides = SessionOptions::parse_config_overrides(config_overrides)
            .map_err(session::SessionError::ConfigBuild)?;
        let harness_overrides =
            SessionOptions::resolve_harness_overrides(harness_overrides, &work_dir);
        let env_vars = self
            .env_vars
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        let session_config = session::SessionConfig {
            codex_home: self.codex_home.clone(),
            env_vars,
            work_dir_str: work_dir.to_string_lossy().to_string(),
            config_overrides: cli_kv_overrides,
            harness_overrides,
        };

        let session_handle = self.rt_handle.clone();
        let thread_id = session::resume_session(
            self.thread_manager.clone(),
            self.auth_manager.clone(),
            session_config,
            session_path,
            callback,
            session_handle,
        )
        .await?;

        Ok(thread_id)
    }

    pub async fn resume_session_from_initial_history(
        &self,
        initial_history: InitialHistory,
        work_dir: PathBuf,
        options: SessionOptions,
        callback: Arc<dyn session::SessionCallback>,
    ) -> Result<ThreadId, session::SessionError> {
        let work_dir = android_private_path::normalize_for_current_app(
            work_dir.as_path(),
            self.codex_home.as_path(),
        );
        let SessionOptions {
            config_overrides,
            harness_overrides,
            extra: _,
            ..
        } = options;
        let cli_kv_overrides = SessionOptions::parse_config_overrides(config_overrides)
            .map_err(session::SessionError::ConfigBuild)?;
        let harness_overrides =
            SessionOptions::resolve_harness_overrides(harness_overrides, &work_dir);
        let env_vars = self
            .env_vars
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        let session_config = session::SessionConfig {
            codex_home: self.codex_home.clone(),
            env_vars,
            work_dir_str: work_dir.to_string_lossy().to_string(),
            config_overrides: cli_kv_overrides,
            harness_overrides,
        };

        let session_handle = self.rt_handle.clone();
        session::resume_session_from_initial_history(
            self.thread_manager.clone(),
            self.auth_manager.clone(),
            session_config,
            initial_history,
            callback,
            session_handle,
        )
        .await
    }

    pub async fn resume_session_from_config(
        &self,
        config: codex_core::config::Config,
        initial_history: InitialHistory,
        client_mcp_extensions: codex_protocol::mcp::ClientMcpExtensions,
        callback: Arc<dyn session::SessionCallback>,
    ) -> Result<ThreadId, session::SessionError> {
        session::resume_session_from_config(
            self.thread_manager.clone(),
            self.auth_manager.clone(),
            config,
            initial_history,
            client_mcp_extensions,
            callback,
            self.rt_handle.clone(),
        )
        .await
    }

    pub async fn stop_session(&self, thread_id: ThreadId) {
        self.thread_manager.remove_thread(&thread_id).await;
    }
}

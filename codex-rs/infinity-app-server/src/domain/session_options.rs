use codex_core::config::ConfigOverrides;
use codex_protocol::config_types::ApprovalsReviewer;
use codex_protocol::config_types::SandboxMode;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::ThreadHistoryMode;
use serde::Deserialize;
use std::path::Path;
use std::path::PathBuf;

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub struct SessionOptions {
    pub config_overrides: Vec<String>,
    pub harness_overrides: Option<SessionHarnessOverrides>,
    pub dynamic_tools: Vec<codex_protocol::dynamic_tools::DynamicToolSpec>,
    pub history_mode: Option<ThreadHistoryMode>,
    pub extra: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub struct SessionHarnessOverrides {
    pub model: Option<String>,
    pub review_model: Option<String>,
    pub cwd: Option<String>,
    pub approval_policy: Option<AskForApproval>,
    pub sandbox_mode: Option<SandboxMode>,
    pub model_provider: Option<String>,
    pub config_profile: Option<String>,
    pub codex_linux_sandbox_exe: Option<String>,
    pub base_instructions: Option<String>,
    pub developer_instructions: Option<String>,
    pub approvals_reviewer: Option<ApprovalsReviewer>,
    /// 模型请求的服务档位覆盖，和 TUI 的服务档位选择共用同一个底层 `service_tier` 字段。
    ///
    /// TUI 的 fast 模式只是其中一个入口：它会选择当前模型 catalog 中的 fast 档位；
    /// 当前内置 `ServiceTier::Fast` 对应请求值 `priority`。该值最终会作为请求里的
    /// `service_tier` 传给模型后端。这里用字符串而不是 `ServiceTier` 枚举，是为了允许
    /// `priority`、`flex`、`default` 之外的新档位 ID。
    /// `Some(Some(value))` 表示覆盖为指定档位，`Some(None)` 表示显式清空，`None` 表示本次不覆盖。
    pub service_tier: Option<Option<String>>,
    pub compact_prompt: Option<String>,
    pub include_apply_patch_tool: Option<bool>,
    pub show_raw_agent_reasoning: Option<bool>,
    pub tools_web_search_request: Option<bool>,
    pub ephemeral: Option<bool>,
    pub additional_writable_roots: Vec<String>,
}

impl SessionOptions {
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    pub fn parse_config_overrides(
        config_overrides: Vec<String>,
    ) -> Result<Vec<(String, toml::Value)>, String> {
        let cli_overrides = codex_utils_cli::CliConfigOverrides {
            raw_overrides: config_overrides,
        };
        cli_overrides.parse_overrides()
    }

    pub fn resolve_harness_overrides(
        harness_overrides: Option<SessionHarnessOverrides>,
        work_dir: &Path,
    ) -> ConfigOverrides {
        if let Some(harness) = harness_overrides {
            harness.to_config_overrides(work_dir)
        } else {
            ConfigOverrides {
                cwd: Some(work_dir.to_path_buf()),
                ..Default::default()
            }
        }
    }
}

impl SessionHarnessOverrides {
    pub fn to_config_overrides(&self, work_dir: &Path) -> ConfigOverrides {
        let cwd = self
            .cwd
            .as_ref()
            .map(PathBuf::from)
            .unwrap_or_else(|| work_dir.to_path_buf());
        ConfigOverrides {
            model: self.model.clone(),
            review_model: self.review_model.clone(),
            approval_policy: self.approval_policy,
            sandbox_mode: self.sandbox_mode,
            model_provider: self.model_provider.clone(),
            base_instructions: self.base_instructions.clone(),
            developer_instructions: self.developer_instructions.clone(),
            approvals_reviewer: self.approvals_reviewer,
            service_tier: self.service_tier.clone(),
            compact_prompt: self.compact_prompt.clone(),
            show_raw_agent_reasoning: self.show_raw_agent_reasoning,
            tools_web_search_request: self.tools_web_search_request,
            ephemeral: self.ephemeral,
            cwd: Some(cwd),
            codex_linux_sandbox_exe: self.codex_linux_sandbox_exe.as_ref().map(PathBuf::from),
            additional_writable_roots: self
                .additional_writable_roots
                .iter()
                .map(PathBuf::from)
                .collect(),
            ..Default::default()
        }
    }
}

use std::sync::Arc;

use codex_code_mode_protocol::CodeModeSession;
use codex_code_mode_protocol::CodeModeSessionCellExecutionLimits;
use codex_code_mode_protocol::CodeModeSessionOptions;
use codex_code_mode_protocol::CodeModeSessionProvider;
use codex_code_mode_protocol::CodeModeSessionProviderFuture;
use codex_code_mode_runtime::InProcessCodeModeSession;

/// 只负责校验并创建上游 session，不复制执行、等待或工具调度逻辑。
pub struct NativeCodeModeSessionProvider {
    _private: (),
}

impl NativeCodeModeSessionProvider {
    pub fn new() -> Result<Self, String> {
        require_sandbox_enabled_v8()?;
        Ok(Self { _private: () })
    }
}

/// 在创建任何 isolate 前校验实际链接的归档，而不是只相信 Cargo feature。
pub fn require_sandbox_enabled_v8() -> Result<(), String> {
    unsafe extern "C" {
        fn v8__V8__IsSandboxEnabled() -> bool;
    }
    // SAFETY: 这是锁定 rusty_v8 提供的无参数配置查询，不需要先初始化 V8。
    if !unsafe { v8__V8__IsSandboxEnabled() } {
        return Err("Code Mode 需要启用 Sandbox 的 V8；当前原生构建产物不匹配".to_string());
    }
    Ok(())
}

impl CodeModeSessionProvider for NativeCodeModeSessionProvider {
    fn availability(&self) -> Result<(), String> {
        require_sandbox_enabled_v8()
    }

    fn create_session(&self) -> CodeModeSessionProviderFuture<'_> {
        self.create_session_with_limits(CodeModeSessionCellExecutionLimits::default())
    }

    fn create_session_with_limits<'a>(
        &'a self,
        limits: CodeModeSessionCellExecutionLimits,
    ) -> CodeModeSessionProviderFuture<'a> {
        self.create_session_with_options(CodeModeSessionOptions {
            cell_execution_limits: limits,
            ..Default::default()
        })
    }

    fn create_session_with_options<'a>(
        &'a self,
        options: CodeModeSessionOptions,
    ) -> CodeModeSessionProviderFuture<'a> {
        Box::pin(async move {
            // 上游进程内 session 会剥离堆上限；不能把这一行为伪装成限制已生效。
            if options.cell_execution_limits.max_heap_size_bytes.is_some() {
                return Err("上游进程内 Code Mode 不支持逐 cell 的堆内存上限".to_string());
            }
            let session: Arc<dyn CodeModeSession> =
                Arc::new(InProcessCodeModeSession::with_options(options, None));
            Ok(session)
        })
    }
}

#[cfg(test)]
#[path = "native_tests.rs"]
mod tests;

//! iOS 宿主的本机进程执行策略。

use crate::app::global_state::LocalProcessExecution;

// 普通 iOS 应用不能创建子进程，但仍可显式接入外部执行环境。
pub(crate) const DEFAULT_LOCAL_PROCESS_EXECUTION: LocalProcessExecution =
    LocalProcessExecution::Disabled;

pub(crate) const fn validate_local_process_execution(
    execution: LocalProcessExecution,
) -> Result<(), &'static str> {
    match execution {
        LocalProcessExecution::Disabled | LocalProcessExecution::EmbeddedWorkers => Ok(()),
        LocalProcessExecution::Enabled => Err("iOS 不支持注册本机进程执行环境"),
    }
}

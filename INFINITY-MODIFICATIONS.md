---
date: 2026-12-20
commit: def35dcf1e
---

# Eyo 对 Codex 的修改声明

本仓库是 [OpenAI Codex](https://github.com/openai/codex) 的 Eyo 分支。Eyo 对下列上游文件作了修改；上游著作权和归属声明保持不变。Codex 使用 Apache License 2.0，见原有 [LICENSE](LICENSE) 与 [NOTICE](NOTICE)。

## 对照基准与分发状态

清单以 [Codex `rust-v0.179.0`](https://github.com/openai/codex/tree/rust-v0.179.0)（`def35dcf1e`）为基准，记录当前分支仍保留的差异。

本文件是统一声明与核对清单，不替代 [Apache 2.0 第 4(b) 条](https://www.apache.org/licenses/LICENSE-2.0.html#redistribution) 要求的逐文件修改声明。修改过的 Rust、TOML 与 Cargo 锁文件在首行标注修改者及项目。两个生成的 JSON 文件不能直接添加注释，分别附有 [Bazel 锁文件旁注](MODULE.bazel.lock.NOTICE) 和 [配置模式旁注](codex-rs/core/config.schema.json.NOTICE)。分发时将旁注与对应文件一起保留；旁注不是文件内声明，分发这两个生成文件前需单独核对许可要求。

## 修改过的上游文件

### 工作区依赖与生成文件

引入 Eyo 自有组件及其构建依赖；同步 Cargo、Bazel 锁文件与模型协议配置 schema。

- [`MODULE.bazel.lock`](MODULE.bazel.lock)
- [`codex-rs/Cargo.lock`](codex-rs/Cargo.lock)
- [`codex-rs/Cargo.toml`](codex-rs/Cargo.toml)
- [`codex-rs/core/config.schema.json`](codex-rs/core/config.schema.json)

### 移动端市场 Git

Android 和 iOS 的添加市场、更新市场、Git 插件安装及官方精选目录同步使用进程内 Git。上游保留暂存、清单校验和激活流程，并公开官方目录同步阶段。`PluginsManager` 提供实例级禁用开关，本宿主关闭官方目录自动同步，其他客户端维持原行为。

- [`codex-rs/core-plugins/Cargo.toml`](codex-rs/core-plugins/Cargo.toml)
- [`codex-rs/core-plugins/src/marketplace_add/install.rs`](codex-rs/core-plugins/src/marketplace_add/install.rs)
- [`codex-rs/core-plugins/src/marketplace_upgrade.rs`](codex-rs/core-plugins/src/marketplace_upgrade.rs)
- [`codex-rs/core-plugins/src/marketplace_upgrade/activation.rs`](codex-rs/core-plugins/src/marketplace_upgrade/activation.rs)
- [`codex-rs/core-plugins/src/loader.rs`](codex-rs/core-plugins/src/loader.rs)
- [`codex-rs/core-plugins/src/startup_sync.rs`](codex-rs/core-plugins/src/startup_sync.rs)
- [`codex-rs/core-plugins/src/manager.rs`](codex-rs/core-plugins/src/manager.rs)
- [`codex-rs/core-plugins/src/lib.rs`](codex-rs/core-plugins/src/lib.rs)
- [`codex-rs/core-plugins/src/manager/marketplace_listing_tests.rs`](codex-rs/core-plugins/src/manager/marketplace_listing_tests.rs)
- [`codex-rs/core-plugins/src/marketplace.rs`](codex-rs/core-plugins/src/marketplace.rs)

### 宿主集成与队列

接入应用自有传输与服务注入；协调线程重载、模型切换和队列调度。

- [`codex-rs/app-server/src/config_manager.rs`](codex-rs/app-server/src/config_manager.rs)
- [`codex-rs/app-server/src/extensions.rs`](codex-rs/app-server/src/extensions.rs)
- [`codex-rs/app-server/src/lib.rs`](codex-rs/app-server/src/lib.rs)
- [`codex-rs/app-server/src/mcp_refresh.rs`](codex-rs/app-server/src/mcp_refresh.rs)
- [`codex-rs/app-server/src/message_processor.rs`](codex-rs/app-server/src/message_processor.rs)
- [`codex-rs/app-server/src/request_processors/command_exec_processor.rs`](codex-rs/app-server/src/request_processors/command_exec_processor.rs)
- [`codex-rs/app-server/src/request_processors/mcp_processor.rs`](codex-rs/app-server/src/request_processors/mcp_processor.rs)
- [`codex-rs/app-server/src/request_processors/thread_processor.rs`](codex-rs/app-server/src/request_processors/thread_processor.rs)
- [`codex-rs/app-server/src/request_processors/thread_queue_processor.rs`](codex-rs/app-server/src/request_processors/thread_queue_processor.rs)
- [`codex-rs/ext/queue/src/lib.rs`](codex-rs/ext/queue/src/lib.rs)
- [`codex-rs/ext/queue/src/service.rs`](codex-rs/ext/queue/src/service.rs)

### 模型、会话与上下文

接入模型协议适配、线程历史贡献器、上下文重建和子代理相关配置。

- [`codex-rs/config/src/thread_config/remote.rs`](codex-rs/config/src/thread_config/remote.rs)
- [`codex-rs/core/Cargo.toml`](codex-rs/core/Cargo.toml)
- [`codex-rs/core/src/client.rs`](codex-rs/core/src/client.rs)
- [`codex-rs/core/src/codex_delegate.rs`](codex-rs/core/src/codex_delegate.rs)
- [`codex-rs/core/src/codex_thread.rs`](codex-rs/core/src/codex_thread.rs)
- [`codex-rs/core/src/config/mod.rs`](codex-rs/core/src/config/mod.rs)
- [`codex-rs/core/src/lib.rs`](codex-rs/core/src/lib.rs)
- [`codex-rs/core/src/session/handlers.rs`](codex-rs/core/src/session/handlers.rs)
- [`codex-rs/core/src/session/mod.rs`](codex-rs/core/src/session/mod.rs)
- [`codex-rs/core/src/session/session.rs`](codex-rs/core/src/session/session.rs)
- [`codex-rs/core/src/thread_manager.rs`](codex-rs/core/src/thread_manager.rs)
- [`codex-rs/core/src/tools/code_mode/execute_handler.rs`](codex-rs/core/src/tools/code_mode/execute_handler.rs)
- [`codex-rs/core/src/tools/spec_plan.rs`](codex-rs/core/src/tools/spec_plan.rs)
- [`codex-rs/ext/extension-api/src/contributors.rs`](codex-rs/ext/extension-api/src/contributors.rs)
- [`codex-rs/model-provider-info/src/lib.rs`](codex-rs/model-provider-info/src/lib.rs)

### MCP 连接与凭据

让同一会话重载时能交接仍适用的连接，并重新绑定回调；共用凭据读取路径。

- [`codex-rs/codex-mcp/src/auth.rs`](codex-rs/codex-mcp/src/auth.rs)
- [`codex-rs/codex-mcp/src/auth_tests.rs`](codex-rs/codex-mcp/src/auth_tests.rs)
- [`codex-rs/codex-mcp/src/binding.rs`](codex-rs/codex-mcp/src/binding.rs)
- [`codex-rs/codex-mcp/src/connection_manager.rs`](codex-rs/codex-mcp/src/connection_manager.rs)
- [`codex-rs/codex-mcp/src/connection_manager_tests.rs`](codex-rs/codex-mcp/src/connection_manager_tests.rs)
- [`codex-rs/codex-mcp/src/rmcp_client.rs`](codex-rs/codex-mcp/src/rmcp_client.rs)
- [`codex-rs/codex-mcp/src/elicitation.rs`](codex-rs/codex-mcp/src/elicitation.rs)
- [`codex-rs/codex-mcp/src/elicitation_tests.rs`](codex-rs/codex-mcp/src/elicitation_tests.rs)
- [`codex-rs/codex-mcp/src/lib.rs`](codex-rs/codex-mcp/src/lib.rs)
- [`codex-rs/codex-mcp/src/mcp/mod.rs`](codex-rs/codex-mcp/src/mcp/mod.rs)
- [`codex-rs/codex-mcp/src/runtime.rs`](codex-rs/codex-mcp/src/runtime.rs)
- [`codex-rs/codex-mcp/src/server.rs`](codex-rs/codex-mcp/src/server.rs)
- [`codex-rs/core/src/session/mcp.rs`](codex-rs/core/src/session/mcp.rs)
- [`codex-rs/core/src/session/mcp_runtime.rs`](codex-rs/core/src/session/mcp_runtime.rs)
- [`codex-rs/core/tests/suite/mcp_extension_protocol.rs`](codex-rs/core/tests/suite/mcp_extension_protocol.rs)

### 执行环境与平台适配

接入宿主提供的执行环境和进程附件，表达不同文件系统隔离边界，并约束移动平台的原生依赖。

- [`codex-rs/core/src/environment_selection.rs`](codex-rs/core/src/environment_selection.rs)
- [`codex-rs/core/src/tools/handlers/unified_exec/preparation.rs`](codex-rs/core/src/tools/handlers/unified_exec/preparation.rs)
- [`codex-rs/core/src/tools/handlers/unified_exec/exec_command.rs`](codex-rs/core/src/tools/handlers/unified_exec/exec_command.rs)
- [`codex-rs/core/src/tools/runtimes/unified_exec.rs`](codex-rs/core/src/tools/runtimes/unified_exec.rs)
- [`codex-rs/core/src/tools/sandboxing.rs`](codex-rs/core/src/tools/sandboxing.rs)
- [`codex-rs/core/src/tools/sandboxing_tests.rs`](codex-rs/core/src/tools/sandboxing_tests.rs)
- [`codex-rs/core/src/unified_exec/process_manager.rs`](codex-rs/core/src/unified_exec/process_manager.rs)
- [`codex-rs/exec-server-protocol/src/lib.rs`](codex-rs/exec-server-protocol/src/lib.rs)
- [`codex-rs/exec-server-protocol/src/protocol.rs`](codex-rs/exec-server-protocol/src/protocol.rs)
- [`codex-rs/exec-server/Cargo.toml`](codex-rs/exec-server/Cargo.toml)
- [`codex-rs/exec-server/src/environment.rs`](codex-rs/exec-server/src/environment.rs)
- [`codex-rs/exec-server/src/environment/accepted.rs`](codex-rs/exec-server/src/environment/accepted.rs)
- [`codex-rs/exec-server/src/environment/discovery_v2.rs`](codex-rs/exec-server/src/environment/discovery_v2.rs)
- [`codex-rs/exec-server/src/lib.rs`](codex-rs/exec-server/src/lib.rs)
- [`codex-rs/exec-server/src/local_process.rs`](codex-rs/exec-server/src/local_process.rs)
- [`codex-rs/exec-server/src/process.rs`](codex-rs/exec-server/src/process.rs)
- [`codex-rs/exec-server/src/server.rs`](codex-rs/exec-server/src/server.rs)
- [`codex-rs/exec-server/src/server/process_handler.rs`](codex-rs/exec-server/src/server/process_handler.rs)
- [`codex-rs/exec-server/src/server/processor.rs`](codex-rs/exec-server/src/server/processor.rs)
- [`codex-rs/exec-server/src/server/session_registry.rs`](codex-rs/exec-server/src/server/session_registry.rs)
- [`codex-rs/exec-server/src/server/transport.rs`](codex-rs/exec-server/src/server/transport.rs)
- [`codex-rs/mxc-sandbox/Cargo.toml`](codex-rs/mxc-sandbox/Cargo.toml)
- [`codex-rs/mxc-sandbox/src/lib.rs`](codex-rs/mxc-sandbox/src/lib.rs)
- [`codex-rs/sandboxing/src/launch.rs`](codex-rs/sandboxing/src/launch.rs)
- [`codex-rs/utils/path-utils/Cargo.toml`](codex-rs/utils/path-utils/Cargo.toml)
- [`codex-rs/utils/path-utils/src/lib.rs`](codex-rs/utils/path-utils/src/lib.rs)
- [`codex-rs/utils/pty/Cargo.toml`](codex-rs/utils/pty/Cargo.toml)
- [`codex-rs/utils/pty/src/pty.rs`](codex-rs/utils/pty/src/pty.rs)
- [`codex-rs/core/src/tools/handlers/unified_exec.rs`](codex-rs/core/src/tools/handlers/unified_exec.rs)

### 本地存储与 Code Mode 构建

保留上游存储流程，按平台选择文件锁和路径处理；显式确定 Code Mode 帧编码的类型。

- [`codex-rs/code-mode-runtime/src/ui/workers.rs`](codex-rs/code-mode-runtime/src/ui/workers.rs)
- [`codex-rs/login/Cargo.toml`](codex-rs/login/Cargo.toml)
- [`codex-rs/login/src/auth/storage.rs`](codex-rs/login/src/auth/storage.rs)
- [`codex-rs/login/src/auth/storage_commit.rs`](codex-rs/login/src/auth/storage_commit.rs)
- [`codex-rs/login/src/oauth_session_storage.rs`](codex-rs/login/src/oauth_session_storage.rs)
- [`codex-rs/message-history/Cargo.toml`](codex-rs/message-history/Cargo.toml)
- [`codex-rs/message-history/src/batch.rs`](codex-rs/message-history/src/batch.rs)
- [`codex-rs/message-history/src/lib.rs`](codex-rs/message-history/src/lib.rs)
- [`codex-rs/rollout/Cargo.toml`](codex-rs/rollout/Cargo.toml)
- [`codex-rs/rollout/src/maintenance.rs`](codex-rs/rollout/src/maintenance.rs)
- [`codex-rs/rollout/src/session_index.rs`](codex-rs/rollout/src/session_index.rs)
- [`codex-rs/rollout/src/writer_lock.rs`](codex-rs/rollout/src/writer_lock.rs)
- [`codex-rs/runtime-agent-instance/Cargo.toml`](codex-rs/runtime-agent-instance/Cargo.toml)
- [`codex-rs/runtime-agent-instance/src/installation_id.rs`](codex-rs/runtime-agent-instance/src/installation_id.rs)
- [`codex-rs/state/Cargo.toml`](codex-rs/state/Cargo.toml)
- [`codex-rs/state/src/runtime/reclamation.rs`](codex-rs/state/src/runtime/reclamation.rs)
- [`codex-rs/memories/write/src/rollout_input.rs`](codex-rs/memories/write/src/rollout_input.rs)
- [`codex-rs/rollout/src/lib.rs`](codex-rs/rollout/src/lib.rs)
- [`codex-rs/rollout/src/list.rs`](codex-rs/rollout/src/list.rs)
- [`codex-rs/rollout/src/ordinal.rs`](codex-rs/rollout/src/ordinal.rs)
- [`codex-rs/rollout/src/recorder.rs`](codex-rs/rollout/src/recorder.rs)
- [`codex-rs/rollout/src/reverse_jsonl_scanner.rs`](codex-rs/rollout/src/reverse_jsonl_scanner.rs)
- [`codex-rs/state/src/audit.rs`](codex-rs/state/src/audit.rs)
- [`codex-rs/state/src/lib.rs`](codex-rs/state/src/lib.rs)
- [`codex-rs/state/src/runtime.rs`](codex-rs/state/src/runtime.rs)
- [`codex-rs/state/src/runtime/memories.rs`](codex-rs/state/src/runtime/memories.rs)
- [`codex-rs/state/src/runtime/memory_versions.rs`](codex-rs/state/src/runtime/memory_versions.rs)
- [`codex-rs/state/src/runtime/thread_metadata.rs`](codex-rs/state/src/runtime/thread_metadata.rs)
- [`codex-rs/state/src/runtime/threads.rs`](codex-rs/state/src/runtime/threads.rs)
- [`codex-rs/thread-store/src/local/model_context.rs`](codex-rs/thread-store/src/local/model_context.rs)
- [`codex-rs/thread-store/src/local/original_history.rs`](codex-rs/thread-store/src/local/original_history.rs)
- [`codex-rs/thread-store/src/local/rollout_lineage.rs`](codex-rs/thread-store/src/local/rollout_lineage.rs)
- [`codex-rs/thread-store/src/local/rollout_migration.rs`](codex-rs/thread-store/src/local/rollout_migration.rs)
- [`codex-rs/thread-store/src/local/rollout_migration/canonicalizer.rs`](codex-rs/thread-store/src/local/rollout_migration/canonicalizer.rs)
- [`codex-rs/thread-store/src/local/rollout_migration/line_parser.rs`](codex-rs/thread-store/src/local/rollout_migration/line_parser.rs)
- [`codex-rs/thread-store/src/local/rollout_migration/line_parser_tests.rs`](codex-rs/thread-store/src/local/rollout_migration/line_parser_tests.rs)
- [`codex-rs/thread-store/src/local/rollout_migration/publish.rs`](codex-rs/thread-store/src/local/rollout_migration/publish.rs)
- [`codex-rs/thread-store/src/local/rollout_migration/subagent.rs`](codex-rs/thread-store/src/local/rollout_migration/subagent.rs)
- [`codex-rs/thread-store/src/local/thread_history_materialization.rs`](codex-rs/thread-store/src/local/thread_history_materialization.rs)

## 在上游模块内新增的文件

这些是 Eyo 新增的接线，不是对上游已有文件的覆盖：

- [`codex-rs/app-server/src/host_hooks.rs`](codex-rs/app-server/src/host_hooks.rs)
- [`codex-rs/core-plugins/src/manager/local_marketplace_catalog.rs`](codex-rs/core-plugins/src/manager/local_marketplace_catalog.rs)
- [`codex-rs/core/src/tools/handlers/unified_exec/embedded.rs`](codex-rs/core/src/tools/handlers/unified_exec/embedded.rs)
- [`codex-rs/exec-server-protocol/src/process_filesystem_isolation.rs`](codex-rs/exec-server-protocol/src/process_filesystem_isolation.rs)
- [`codex-rs/exec-server/src/process/embedded.rs`](codex-rs/exec-server/src/process/embedded.rs)
- [`codex-rs/rollout/src/stored_paths.rs`](codex-rs/rollout/src/stored_paths.rs)
- [`codex-rs/state/src/storage_paths.rs`](codex-rs/state/src/storage_paths.rs)

## Eyo 自有模块

以下目录整体由 Eyo 新增，按模块列出；具体文件和职责见各模块源码与文档：

- [`codex-rs/infinity-agent-tools`](codex-rs/infinity-agent-tools/)
- [`codex-rs/infinity-app-host`](codex-rs/infinity-app-host/)
- [`codex-rs/infinity-app-server`](codex-rs/infinity-app-server/)
- [`codex-rs/infinity-code-mode`](codex-rs/infinity-code-mode/)
- [`codex-rs/infinity-exec-hooks`](codex-rs/infinity-exec-hooks/)
- [`codex-rs/infinity-exec-server`](codex-rs/infinity-exec-server/)
- [`codex-rs/infinity-execution-environments`](codex-rs/infinity-execution-environments/)
- [`codex-rs/infinity-file-lock`](codex-rs/infinity-file-lock/)
- [`codex-rs/infinity-model-provider`](codex-rs/infinity-model-provider/)
- [`codex-rs/infinity-platform`](codex-rs/infinity-platform/)
- [`codex-rs/infinity-plugin-git`](codex-rs/infinity-plugin-git/)
- [`codex-rs/infinity-plugin-host-api`](codex-rs/infinity-plugin-host-api/)
- [`codex-rs/infinity-plugin-host-v8`](codex-rs/infinity-plugin-host-v8/)
- [`codex-rs/infinity-runtime-provider`](codex-rs/infinity-runtime-provider/)
- [`codex-rs/infinity-runtime-provider-protocol`](codex-rs/infinity-runtime-provider-protocol/)

## 维护方式

同步上游或修改其源码后，以实际 Git 差异更新清单；已由上游提供等价实现且本地不再修改的文件应移出并去掉对应标注。重新生成 Cargo 锁文件后检查首行声明是否保留。分发前核对原始许可、归属声明及源码逐文件修改标注；应用离线许可保留原始许可及归属声明，不重复源码路径清单。核对命令：

```sh
git diff --name-status 3ce8141ab3590a1afb0e5845e2e1e90647f36910 -- . ':(exclude)INFINITY-MODIFICATIONS.md'
```

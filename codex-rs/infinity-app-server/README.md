---
date: 2026-11-16
commit: b0606daa9b
---

# 停用的 Infinity app-server 实现

## 状态

这里是独立、但应用不再使用的 Rust 库 crate，保留 Infinity 自行实现的标准 app-server handler、Core 事件翻译、会话 runner、交互待回复表及轮次缓存。

`src/lib.rs` 是库入口；上下文由调用方显式提供 Core 服务引用和运行时句柄，不依赖应用全局状态、UniFFI、WebSocket 监听器或插件宿主。应用专用的 `ext/*` 不属于这个库。

标准消息通过 `handle_jsonrpc_to_payload_for_connection` 分发；`JsonRpcContext::disconnect` 清理对应监听器和动态工具请求。旧交互查询作为库方法保留在 `JsonRpcState`，不注册为现用应用的工具或路由。

## 构建边界

外层 `codex-rs/Cargo.toml` 用 `workspace.exclude` 明确排除本目录。本 crate 自持工作区和依赖声明，不继承外层工作区成员身份，也没有任何现用应用 crate 依赖它。

因此，在外层运行默认构建或 `cargo build --workspace` 都不会编译本 crate。只有显式指定其 manifest，或进入本目录构建时，才会编译：

```sh
cargo check --manifest-path infinity-app-server/Cargo.toml --lib
RUST_MIN_STACK=16777216 cargo test --manifest-path infinity-app-server/Cargo.toml --lib
```

这些命令从 `codex-rs/` 执行。源码仍依赖同一 checkout 内的 Codex crate，独立指包与构建入口独立，不表示可以脱离仓库复制发布。该未发布库的本地 `Cargo.lock` 和 `target/` 不提交。

本 crate 不是应用的备用后端；没有 feature、路由、启动开关或失败后重新接入的路径。

## 当前运行边界

本 crate 不提供应用运行入口，也不承担现用服务的传输和平台适配。现用宿主见 [infinity-app-host](../infinity-app-host/)。

## 行为边界

独立编译通过不表示与上游行为等价，不能因保留了相同协议类型就重新作为应用后端使用。

连接只允许初始化一次；重复初始化及未初始化的普通请求返回 `Invalid Request`。初始化认领在连接表锁内完成，并发请求不能覆盖已经生效的能力和订阅。

`thread/start` 只支持已经接线的参数。`permissions`、`environments`、`runtimeWorkspaceRoots`、`selectedCapabilityRoots`、`allowProviderModelFallback`、`serviceName`、`sessionStartSource`、`threadSource`、`projectId` 和 `daybreakEnabled` 在显式提供时返回不支持错误，不创建线程，也不假装已经生效。这是能力边界，不等同于实现了上游对应功能。

参数校验穷尽解构 `ThreadStartParams`，上游增加字段时，单独编译本 crate 会要求重新核对处理边界，而不是继续静默忽略。

跨提供商历史预处理仍位于 Core 的权威存储读取之前，结果可能被重新读取的历史覆盖，也没有按全部提供商历史片段分别处理。完整修复需要在线程管理器扩展构造边界接入存储后的历史转换，不能只改这段预处理就声称修复。该缺陷仍属于停用实现的已知限制；其它恢复和分叉参数也没有全面对齐上游。

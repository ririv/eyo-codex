---
date: 2026-12-07
commit: b008905823
---

# Infinity Code Mode 平台装配

## 模块定位

本包只组合上游 `CodeModeSessionProvider`、`CodeModeSession` 和执行实现，不重新定义 `exec`／`wait`、工具权限或审批。它不依赖 Android、UniFFI 或 UI 框架。

## 原生 V8 后端

启用 `native-v8` 后，`NativeCodeModeSessionProvider` 直接创建上游公开的 `InProcessCodeModeSession`。执行、等待、抢占、终止、session 存储和嵌套工具全部由 `codex-code-mode-runtime` 实现，不需要额外的 `codex-code-mode-host` 可执行文件。

Android Full 和 Play 都通过 Host 的 `native-code-mode` feature 装配这个后端。桌面仍使用已有的上游独立 host 路径，不因为本包存在而改成进程内执行。

V8 必须与 Cargo 锁定的源码匹配，并启用 Sandbox 与 Pointer Compression；归档与 `src_binding` 必须来自同一次匹配构建。`NativeCodeModeSessionProvider::new` 在创建 isolate 前查询实际链接归档的 Sandbox 配置，错误立即返回，不尝试 WebView 或外部 Provider。

进程内 session 的含义是 V8 线程仍在应用进程内；V8 Sandbox 不是 Android 独立进程隔离。不可恢复的原生故障仍可能影响宿主进程，不能把 Rust Result 错误传播描述成捕获所有 V8 崩溃。

上游 `InProcessCodeModeSession::with_options` 会移除 `max_heap_size_bytes`。本包因此明确拒绝带逐 cell 堆上限的 session 请求；`max_yield_time_ms` 交给上游处理，不能悄悄移除调用方的限制。

## WebView 后端

启用 `webview` 后，`WebViewCodeModeSessionProvider` 通过 `WebViewCodeModeTransport` 发送 JSON 消息，宿主用 `accept_message` 回传结果。原生宿主不实现 session 或 delegate 语义。

`webview/index.html`、`host.js`、`worker.js` 由同一 crate 持有，并通过 `RUNTIME_HTML`、`HOST_JS`、`WORKER_JS` 导出；不得在各平台工程复制一份再分别维护。

宿主在载入 `host.js` 前注入 `globalThis.InfinityCodeModeBridge.postMessage(string)`，并把入站消息交给 `globalThis.CodeModeHost.accept(string)`。只能执行 crate 内的可信资源，不能用任意网页作为执行环境。iOS 独立创建非持久化 WKWebView，以受控 Blob 启动共享 Worker；Worker 继承运行页禁止联网的 CSP。

Rust 桥按 `(session_id, cell_id)` 保存 delegate；JS 在独立 Worker 内执行 cell，按观察请求 ID 处理抢占。终止与关闭必须完成待观察请求、释放工具回调并清除定时器。堆上限同样明确拒绝。

WebView 后端使用客户端输出截断模式；要求服务端截断时，上游 Provider 默认方法明确拒绝，不谎称与原生后端支持完全相同的执行选项。

这套后端由 iPhone 与 iPad 的苹果宿主通过 `webview-code-mode` feature 装配。Host 提供专用 UniFFI 构造器、消息入口和资源读取接口；Apple App 负责 WKWebView 加载及进程退出后的错误回传。Android 不编入 WebView 后端。

## 后端选择

后端由平台构建和宿主构造决定，不是模型工具参数，也没有失败后自动更换后端的路径。Code Mode 的 session factory 与 SSH、Termux、独立 Runtime Provider 的执行环境选择无关。

## 回归

```sh
cargo test -p infinity-code-mode --features webview --lib
node --test infinity-code-mode/tests/webview-host.test.mjs
```

原生测试还需提供正确的目标平台 V8 归档与绑定：

```sh
cargo test -p infinity-code-mode --features native-v8,webview --lib
```

测试覆盖 factory 装配、上游 session 状态隔离、嵌套工具跨抢占续行、脚本错误和不支持的资源限制。编译检查不验证 V8 最终链接与设备执行，也不证明 iOS 后端已经可用。

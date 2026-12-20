//! 平台 Code Mode 装配：原生端复用上游 V8 session，WebView 端保留独立的协议桥。

#[cfg(feature = "native-v8")]
pub mod native;
#[cfg(feature = "webview")]
pub mod webview;

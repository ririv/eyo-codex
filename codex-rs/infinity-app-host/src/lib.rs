#![recursion_limit = "256"]

#[cfg(all(target_os = "android", not(feature = "native-code-mode")))]
compile_error!("Android 宿主必须启用 native-code-mode，Full 与 Play 使用同一上游 V8 后端");
#[cfg(all(target_os = "android", feature = "webview-code-mode"))]
compile_error!("WebView Code Mode 保留给 iOS，不能装配进 Android 宿主");

uniffi::setup_scaffolding!();

pub mod logging;
pub mod platform;
mod plugin_host;
#[cfg(target_os = "android")]
pub use platform::android::jni;
#[cfg(feature = "desktop")]
pub use platform::desktop::ui_ws_server;
mod adapters;
mod app;
pub mod domain;
mod transport;

pub use app::global_state;
pub use app::instance;
pub use app::runtime_env;
pub use app::ui;
pub use domain::storage;

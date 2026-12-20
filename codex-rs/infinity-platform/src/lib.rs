//! Infinity 的操作系统适配原语，不包含应用业务或运行时编排。

#[cfg(target_os = "android")]
pub mod android_openpty;
pub mod android_path;

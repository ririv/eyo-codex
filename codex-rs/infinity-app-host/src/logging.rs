use log::LevelFilter;

#[cfg(target_os = "android")]
pub fn init_logging() {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(LevelFilter::Debug)
            // log-always 保留上游 subscriber 安装后的 logcat 输出；网络库只保留 info。
            .with_filter(
                android_logger::FilterBuilder::new()
                    .parse(
                        "info,infinity_app_host=debug,codex_core=debug,codex_core::tasks=trace,codex_client=debug,codex_api=debug,codex_otel=info",
                    )
                    .build(),
            )
            .with_tag("codex"),
    );
}

#[cfg(not(target_os = "android"))]
pub fn init_logging() {
    static INITIALIZE: std::sync::Once = std::sync::Once::new();
    INITIALIZE.call_once(|| {
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("debug"))
            .filter_module("codex_otel", LevelFilter::Info)
            .init();
    });
}

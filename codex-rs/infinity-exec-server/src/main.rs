#[cfg(unix)]
use std::ffi::OsStr;
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::sync::Arc;

#[cfg(unix)]
use codex_exec_server::ExecServerRuntimeOptions;
#[cfg(unix)]
use codex_http_client::HttpClientFactory;
#[cfg(unix)]
use codex_http_client::OutboundProxyPolicy;
#[cfg(unix)]
mod runtime_provider_wayland;

#[cfg(unix)]
use runtime_provider_wayland::RuntimeProviderWaylandSpawnProvider;
#[cfg(unix)]
use runtime_provider_wayland::WAYLAND_CONTROL_SOCKET_ENV;

#[cfg(unix)]
fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut args = std::env::args_os();
    let _ = args.next();
    let first = args.next();
    if first.as_deref() == Some(OsStr::new(codex_exec_server::CODEX_ARG0_EXEC_HELPER_ARG1)) {
        codex_exec_server::run_arg0_exec_helper_main();
    }
    if first.as_deref() == Some(OsStr::new(codex_exec_server::CODEX_FS_HELPER_ARG1)) {
        codex_exec_server::run_fs_helper_main();
    }
    let second = args.next();
    if first.as_deref() != Some(OsStr::new("--listen"))
        || second.as_deref() != Some(OsStr::new("stdio"))
        || args.next().is_some()
    {
        return Err("expected exactly `--listen stdio`".into());
    }

    let runtime_paths = ExecServerRuntimeOptions::new(std::env::current_exe()?, None)?;
    let control_socket = PathBuf::from(
        std::env::var_os(WAYLAND_CONTROL_SOCKET_ENV)
            .ok_or("INFINITY_WAYLAND_CONTROL_SOCKET must name the Provider control socket")?,
    );
    let spawn_provider = Arc::new(RuntimeProviderWaylandSpawnProvider::new(control_socket));
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(codex_exec_server::run_main_with_process_spawn_provider(
            "stdio",
            runtime_paths,
            HttpClientFactory::new(OutboundProxyPolicy::ReqwestDefault),
            spawn_provider,
        ))
}

#[cfg(not(unix))]
fn main() {
    eprintln!("infinity-exec-server 只支持 Unix 平台");
    std::process::exit(1);
}

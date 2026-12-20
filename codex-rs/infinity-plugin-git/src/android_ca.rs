use foreign_types::ForeignType;
use openssl::x509::X509;
use std::sync::OnceLock;

// Android 的 vendored OpenSSL 使用 no-stdio，不能直接加载 SSL_CERT_FILE。
// 首次 HTTPS 请求前将宿主的 CA 导入同一份 libgit2 证书库，不接管握手校验。
pub(crate) fn prepare(source: &str) -> Result<(), String> {
    if !source.starts_with("https://") {
        return Ok(());
    }
    static INSTALLED: OnceLock<Result<(), String>> = OnceLock::new();
    INSTALLED.get_or_init(install).clone()
}

fn install() -> Result<(), String> {
    let path = std::env::var_os("CODEX_CA_CERTIFICATE")
        .or_else(|| std::env::var_os("SSL_CERT_FILE"))
        .ok_or("Android Git: no CA bundle configured")?;
    let pem =
        std::fs::read(path).map_err(|err| format!("Android Git: cannot read CA bundle: {err}"))?;
    let certs = X509::stack_from_pem(&pem)
        .map_err(|err| format!("Android Git: invalid CA bundle: {err}"))?;
    if certs.is_empty() {
        return Err("Android Git: empty CA bundle".into());
    }
    libgit2_sys::init();
    for cert in certs {
        // SAFETY: libgit2 的公开选项接收 X509*，成功后证书库持有自己的引用。
        // 本模块与 libgit2-sys 链接同一份 openssl-sys，指针在调用期间有效。
        let rc = unsafe {
            libgit2_sys::git_libgit2_opts(
                libgit2_sys::GIT_OPT_ADD_SSL_X509_CERT as std::ffi::c_int,
                cert.as_ptr(),
            )
        };
        if rc < 0 {
            return Err(super::git_error(git2::Error::last_error(rc)));
        }
    }
    Ok(())
}

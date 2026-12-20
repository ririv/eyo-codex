use log::info;
use log::warn;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::path::PathBuf;

const ANDROID_CA_SOURCE_DIRS: [&str; 2] = [
    "/system/etc/security/cacerts",
    "/apex/com.android.conscrypt/cacerts",
];
const CODEX_CA_CERT_ENV: &str = "CODEX_CA_CERTIFICATE";
const SSL_CERT_FILE_ENV: &str = "SSL_CERT_FILE";

pub fn prepare_android_ca_bundle(codex_home: &Path, env_vars: &mut HashMap<String, String>) {
    if env_vars
        .get(CODEX_CA_CERT_ENV)
        .is_some_and(|value| !value.is_empty())
        || env_vars
            .get(SSL_CERT_FILE_ENV)
            .is_some_and(|value| !value.is_empty())
    {
        info!("跳过 Android 系统证书导出，用户已显式配置 CA 环境变量");
        return;
    }

    let Some(source_dir) = find_android_ca_source_dir() else {
        warn!("未找到 Android 系统证书目录，保留默认 TLS 行为");
        return;
    };

    match write_android_ca_bundle(codex_home, &source_dir) {
        Ok(bundle_path) => {
            let bundle = bundle_path.display().to_string();
            env_vars.insert(SSL_CERT_FILE_ENV.to_string(), bundle.clone());
            unsafe {
                std::env::set_var(SSL_CERT_FILE_ENV, bundle.clone());
            }
            info!("已导出 Android 系统证书 bundle，供 TLS 客户端显式加载: {bundle}");
        }
        Err(err) => {
            warn!("导出 Android 系统证书 bundle 失败，保留默认 TLS 行为: {err}");
        }
    }
}

fn find_android_ca_source_dir() -> Option<PathBuf> {
    ANDROID_CA_SOURCE_DIRS
        .iter()
        .map(PathBuf::from)
        .find(|path| path.is_dir())
}

fn write_android_ca_bundle(codex_home: &Path, source_dir: &Path) -> Result<PathBuf, String> {
    let mut certificate_paths = fs::read_dir(source_dir)
        .map_err(|err| format!("读取系统证书目录失败（{}）：{err}", source_dir.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect::<Vec<_>>();

    certificate_paths.sort();
    if certificate_paths.is_empty() {
        return Err(format!("系统证书目录为空：{}", source_dir.display()));
    }

    let ca_dir = codex_home.join("cache").join("tls");
    fs::create_dir_all(&ca_dir)
        .map_err(|err| format!("创建 TLS 缓存目录失败（{}）：{err}", ca_dir.display()))?;
    let bundle_path = ca_dir.join("android-system-ca-bundle.pem");

    let mut bundle = Vec::new();
    for certificate_path in certificate_paths {
        let pem = fs::read(&certificate_path)
            .map_err(|err| format!("读取系统证书失败（{}）：{err}", certificate_path.display()))?;
        bundle.extend_from_slice(&pem);
        if !pem.ends_with(b"\n") {
            bundle.push(b'\n');
        }
    }

    fs::write(&bundle_path, bundle)
        .map_err(|err| format!("写入 TLS bundle 失败（{}）：{err}", bundle_path.display()))?;
    Ok(bundle_path)
}

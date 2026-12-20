//! POSIX path conversion for direct SSH targets.

use std::io;

use codex_utils_path_uri::PathConvention;
use codex_utils_path_uri::PathUri;

pub(super) fn remote_path(path: &PathUri) -> io::Result<String> {
    if path.infer_path_convention() != Some(PathConvention::Posix) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "直接 SSH 模式只接受 POSIX 路径",
        ));
    }
    let path = path.inferred_native_path_string();
    if !path.starts_with('/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "远端路径必须是绝对路径",
        ));
    }
    Ok(path)
}

pub(super) fn path_uri(path: &str) -> io::Result<PathUri> {
    PathUri::from_host_native_path(path)
}

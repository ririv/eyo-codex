use std::path::PathBuf;

/// 将 Android 主用户私有目录的等价路径统一为稳定的存储键。
/// 调用方只应在 Android 路径比较和持久化边界使用，不能用于远端路径。
pub fn normalize_private_data_alias(path: PathBuf) -> PathBuf {
    // canonicalize 可能返回 /data/data，而 Android app 通常提供 /data/user/0。
    // SQLite 的 cwd 查询是精确匹配，存储和过滤必须使用相同规范。
    let Some(path_str) = path.to_str() else {
        return path;
    };
    let Some(rest) = path_str.strip_prefix("/data/data/") else {
        return path;
    };
    PathBuf::from(format!("/data/user/0/{rest}"))
}

#[cfg(test)]
#[path = "android_path_tests.rs"]
mod tests;

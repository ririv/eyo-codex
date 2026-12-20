use super::normalize_private_data_alias;
use std::path::PathBuf;

#[test]
fn legacy_alias_uses_user_zero_private_data_path() {
    assert_eq!(
        normalize_private_data_alias(PathBuf::from("/data/data/example.app/files/workspace")),
        PathBuf::from("/data/user/0/example.app/files/workspace"),
    );
}

#[test]
fn other_paths_are_unchanged() {
    for path in [
        "/data/user/0/example.app/files/workspace",
        "/data/user/10/example.app/files",
        "/data/database/workspace",
        "/home/user/workspace",
    ] {
        assert_eq!(
            normalize_private_data_alias(PathBuf::from(path)),
            PathBuf::from(path)
        );
    }
}

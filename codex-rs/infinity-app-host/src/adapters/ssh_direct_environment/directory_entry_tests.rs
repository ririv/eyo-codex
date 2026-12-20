use super::*;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn resolves_directory_and_file_links_without_renaming_them() {
    for (permissions, expected) in [(0o040755, (true, false)), (0o100644, (false, true))] {
        let link = FileAttributes {
            permissions: Some(0o120777),
            ..Default::default()
        };
        let target = FileAttributes {
            permissions: Some(permissions),
            ..Default::default()
        };
        let result = resolve("alias".into(), link, async { Ok(target) })
            .await
            .unwrap();
        assert_eq!(
            (
                result.file_name.as_str(),
                result.is_directory,
                result.is_file
            ),
            ("alias", expected.0, expected.1)
        );
    }
}

#[tokio::test]
async fn ordinary_entries_do_not_require_an_extra_request() {
    let metadata = FileAttributes {
        permissions: Some(0o040755),
        ..Default::default()
    };
    let result = resolve("folder".into(), metadata, async {
        panic!("不应查询目标")
    })
    .await
    .unwrap();
    assert!(result.is_directory);
}

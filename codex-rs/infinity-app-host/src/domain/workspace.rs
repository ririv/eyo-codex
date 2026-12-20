use std::path::Path;
use std::path::PathBuf;

pub(crate) const STANDALONE_WORKSPACES_DIR: &str = "chat-workspaces";

pub fn get_or_create_default_workspace(codex_home: &Path) -> Result<PathBuf, std::io::Error> {
    let base_dir = codex_home.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "Codex 主目录必须有父目录")
    })?;
    let default_workspace = base_dir.join("workspace");
    std::fs::create_dir_all(&default_workspace)?;
    Ok(default_workspace)
}

/// 为不关联项目的本机新会话创建独立、持久的工作区。
pub(crate) async fn create_standalone_workspace(codex_home: &Path) -> std::io::Result<PathBuf> {
    let files_dir = codex_home.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "Codex 主目录必须有父目录")
    })?;
    let root = files_dir.join(STANDALONE_WORKSPACES_DIR);
    tokio::fs::create_dir_all(&root).await?;
    // 线程 ID 由上游创建；先分配独立目录，再把路径随 thread/start 持久化。
    let workspace = root.join(uuid::Uuid::new_v4().to_string());
    tokio::fs::create_dir(&workspace).await?;
    Ok(workspace)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_workspace_is_created_and_reused() -> std::io::Result<()> {
        let root = tempfile::tempdir()?;
        let home = root.path().join(".codex");
        let workspace = get_or_create_default_workspace(&home)?;
        assert_eq!(workspace, root.path().join("workspace"));
        assert!(workspace.is_dir());
        assert_eq!(get_or_create_default_workspace(&home)?, workspace);
        Ok(())
    }

    #[test]
    fn existing_file_cannot_be_used_as_workspace() -> std::io::Result<()> {
        let root = tempfile::tempdir()?;
        std::fs::write(root.path().join("workspace"), "not a directory")?;
        assert!(get_or_create_default_workspace(&root.path().join(".codex")).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn standalone_chats_have_separate_persistent_directories() -> std::io::Result<()> {
        let root = tempfile::tempdir()?;
        let home = root.path().join("codex_home");
        let first = create_standalone_workspace(&home).await?;
        let second = create_standalone_workspace(&home).await?;
        let workspace_root = root.path().join("chat-workspaces");
        assert_eq!(first.parent(), Some(workspace_root.as_path()));
        assert_eq!(second.parent(), Some(workspace_root.as_path()));
        assert_ne!(first, second);
        tokio::fs::write(first.join("report.md"), b"first").await?;
        assert!(!second.join("report.md").exists());
        assert_eq!(tokio::fs::read(first.join("report.md")).await?, b"first");
        Ok(())
    }

    #[tokio::test]
    async fn standalone_allocation_reports_filesystem_failure() -> std::io::Result<()> {
        let root = tempfile::tempdir()?;
        tokio::fs::write(root.path().join("chat-workspaces"), b"not a directory").await?;
        assert!(
            create_standalone_workspace(&root.path().join("codex_home"))
                .await
                .is_err()
        );
        Ok(())
    }
}

use std::path::Path;
use std::path::PathBuf;

pub fn get_or_create_default_workspace(codex_home: &Path) -> Result<PathBuf, std::io::Error> {
    let base_dir = codex_home.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "Codex 主目录必须有父目录")
    })?;
    let default_workspace = base_dir.join("workspace");
    std::fs::create_dir_all(&default_workspace)?;
    Ok(default_workspace)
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
}

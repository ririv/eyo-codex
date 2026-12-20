use super::*;
use git2::{Repository, Signature};
use tempfile::tempdir;
type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn fixture(root: &Path) -> Result<(String, String, String)> {
    let source = root.join("source");
    let repo = Repository::init(&source)?;
    repo.set_head("refs/heads/main")?;
    let signature = Signature::now("test", "test@example.com")?;
    let mut index = repo.index()?;
    for file in [
        ".agents/plugins/marketplace.json",
        ".agents/plugins/api_marketplace.json",
        "README",
        "plugins/catalog",
        "plugins/demo/plugin.json",
        "plugins/other/ignore",
        "skip/ignore",
    ] {
        let path = source.join(file);
        std::fs::create_dir_all(path.parent().ok_or("no parent")?)?;
        std::fs::write(path, "old")?;
        index.add_path(Path::new(file))?;
    }
    let tree = repo.find_tree(index.write_tree()?)?;
    let old = repo.commit(Some("HEAD"), &signature, &signature, "first", &tree, &[])?;
    let parent = repo.find_commit(old)?;
    repo.branch("previous", &parent, false)?;
    repo.tag("release", parent.as_object(), &signature, "release", false)?;
    std::fs::write(source.join("README"), "new")?;
    index.add_path(Path::new("README"))?;
    let tree = repo.find_tree(index.write_tree()?)?;
    let new = repo.commit(
        Some("HEAD"),
        &signature,
        &signature,
        "next",
        &tree,
        &[&parent],
    )?;
    Ok((
        source.to_string_lossy().into_owned(),
        old.to_string(),
        new.to_string(),
    ))
}

const TIMEOUT: Duration = Duration::from_secs(30);

#[test]
fn curated_stage_keeps_both_catalogs_at_the_checked_revision() -> Result {
    let root = tempdir()?;
    let (url, old, _) = fixture(root.path())?;
    // 模拟查询之后默认分支前进：仍须按查询时的提交准备目录。
    let (stage, revision) = stage_upgrade(
        &url,
        Some(&old),
        &[],
        tempdir()?,
        tempfile::TempDir::path,
        TIMEOUT,
    )?;
    assert_eq!(revision, old);
    assert_eq!(std::fs::read_to_string(stage.path().join("README"))?, "old");
    for file in ["marketplace.json", "api_marketplace.json"] {
        assert!(stage.path().join(".agents/plugins").join(file).is_file());
    }
    Ok(())
}

#[test]
fn upgrade_returns_verified_revision_and_owns_stage_until_completion() -> Result {
    let root = tempdir()?;
    let (url, _, new) = fixture(root.path())?;
    let (stage, revision) = stage_upgrade(&url, None, &[], tempdir()?, |dir| dir.path(), TIMEOUT)?;
    assert_eq!(revision, new);
    assert_eq!(std::fs::read_to_string(stage.path().join("README"))?, "new");
    Ok(())
}

#[test]
fn timeout_discards_late_results() -> Result {
    let (release, wait) = mpsc::channel();
    let (done, finished) = mpsc::channel();
    let result = timed(Duration::from_millis(10), move || {
        wait.recv().map_err(|e| e.to_string())?;
        done.send(()).map_err(|e| e.to_string())?;
        Ok("late revision")
    });
    assert!(matches!(result, Err(message) if message.contains("timed out")));
    release.send(())?;
    finished.recv_timeout(TIMEOUT)?;
    Ok(())
}

#[test]
fn remote_revision_matches_checkout_for_head_branch_and_annotated_tag() -> Result {
    let root = tempdir()?;
    let (url, old, new) = fixture(root.path())?;
    for (name, expected) in [
        (None, &new),
        (Some("previous"), &old),
        (Some("refs/heads/previous"), &old),
        (Some("release"), &old),
        (Some("refs/tags/release"), &old),
        (Some(old.as_str()), &old),
    ] {
        let dest = tempdir()?;
        assert_eq!(&remote_revision(&url, name, TIMEOUT)?, expected);
        let id = clone_marketplace(&url, name, &[], dest.path(), TIMEOUT)?;
        assert_eq!(&id, expected);
        assert_eq!(
            Repository::open(dest.path())?
                .head()?
                .peel_to_commit()?
                .id()
                .to_string(),
            id
        );
        assert_eq!(
            std::fs::read_to_string(dest.path().join("README"))?,
            if expected == &new { "new" } else { "old" }
        );
    }
    Ok(())
}

#[test]
fn marketplace_keeps_ancestor_files_only() -> Result {
    let root = tempdir()?;
    let (url, _, _) = fixture(root.path())?;
    let dest = root.path().join("stage");
    clone_marketplace(&url, None, &["plugins/demo".into()], &dest, TIMEOUT)?;
    for path in ["README", "plugins/catalog", "plugins/demo/plugin.json"] {
        assert!(dest.join(path).is_file(), "{path}");
    }
    assert!(!dest.join("plugins/other").exists());
    assert!(!dest.join("skip").exists());
    Ok(())
}

#[test]
fn plugin_pin_overrides_branch_and_limits_worktree() -> Result {
    let root = tempdir()?;
    let (url, old, _) = fixture(root.path())?;
    let dest = root.path().join("stage");
    clone_plugin(
        &url,
        Some("main"),
        Some(&old),
        Some("./plugins/demo"),
        &dest,
    )?;
    assert_eq!(
        Repository::open(&dest)?
            .head()?
            .peel_to_commit()?
            .id()
            .to_string(),
        old
    );
    assert!(dest.join("plugins/demo/plugin.json").is_file());
    assert!(!dest.join("plugins/other").exists());
    assert!(!dest.join("README").exists());
    Ok(())
}

#[test]
fn invalid_refs_pins_and_paths_do_not_install_default_branch() -> Result {
    let root = tempdir()?;
    let (url, _, _) = fixture(root.path())?;
    assert!(remote_revision(&url, Some("missing"), TIMEOUT).is_err());
    for (name, pin, path) in [
        (Some("missing"), None, None),
        (None, Some("main"), None),
        (None, Some("0123456789abcdef0123456789abcdef01234567"), None),
        (None, None, Some("../source")),
        (None, None, Some("/tmp")),
        (None, None, Some("plugins/no-such-directory")),
    ] {
        let dest = tempdir()?;
        assert!(clone_plugin(&url, name, pin, path, dest.path()).is_err());
        assert!(!dest.path().join("README").exists());
    }
    Ok(())
}

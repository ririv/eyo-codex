use super::*;
use codex_protocol::ThreadId;
use codex_state::storage_paths::StoragePathLease;
use codex_state::{SqliteConfig, StateRuntime, ThreadMetadataBuilder};

const WORKSPACE: &str = "chat-workspaces/740f6044-bcfc-426d-b82b-527eadaf0657";
const HISTORY: &str = "codex_home/sessions/2026/12/14/rollout-2026-12-14T10-16-50-01a27256-9ea1-71f1-8ce2-08ca9f4c35f7.jsonl";

fn policy(root: PathBuf) -> AppGroupPaths {
    AppGroupPaths {
        root,
        home_name: "codex_home".into(),
    }
}

#[test]
fn selected_project_is_not_rewritten() {
    let paths = policy(PathBuf::from("/appgroup"));
    let project = Path::new("/private/var/mobile/Library/Mobile Documents/project");
    assert_eq!(
        paths.encode(StoredPathKind::WorkingDirectory, project),
        project
    );
    assert_eq!(
        paths.decode(StoredPathKind::WorkingDirectory, project),
        project
    );
}

#[tokio::test]
async fn state_persists_group_references_and_loads_absolute_paths() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let home = root.join("codex_home");
    let _lease = StoragePathLease::register([home.clone()], policy(root.clone()));
    let sqlite = SqliteConfig::new_for_testing(home.try_into()?);
    let state = StateRuntime::init(sqlite.clone(), "test".to_string()).await?;
    let id = ThreadId::new();
    let metadata = ThreadMetadataBuilder::new(
        id,
        root.join(HISTORY),
        "2026-12-14T00:00:00Z".parse()?,
        Default::default(),
    )
    .with_cwd(root.join(WORKSPACE))
    .build("test");
    state.upsert_thread(&metadata).await?;
    let pool = sqlite.open_read_write_pool(&sqlite.state_db_path()).await?;
    let stored =
        sqlx::query_as::<_, (String, String)>("SELECT cwd, rollout_path FROM threads WHERE id = ?")
            .bind(id.to_string())
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        stored,
        (
            format!("{APP_GROUP_REF}/{WORKSPACE}"),
            format!("{APP_GROUP_REF}/{HISTORY}")
        )
    );
    let row = state.get_thread(id).await?.unwrap();
    assert_eq!(row.cwd, root.join(WORKSPACE));
    assert_eq!(row.rollout_path, root.join(HISTORY));
    pool.close().await;
    state.close().await;
    Ok(())
}

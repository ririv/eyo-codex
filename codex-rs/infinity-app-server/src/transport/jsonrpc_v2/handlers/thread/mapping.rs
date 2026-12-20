use crate::domain::session::titles::thread_title_by_id;
use crate::transport::jsonrpc_v2::DEFAULT_MODEL_PROVIDER;
use crate::transport::jsonrpc_v2::JsonRpcContext;
use codex_app_server_protocol as v2;
use codex_app_server_protocol::Thread;
use codex_core::ThreadConfigSnapshot;
use codex_protocol::ThreadId;
use codex_protocol::protocol::SandboxPolicy as CoreSandboxPolicy;
use codex_protocol::protocol::SessionMetaLine;
use codex_protocol::protocol::SessionSource as CoreSessionSource;
use codex_thread_store::StoredThread;
use std::path::Path;
use std::path::PathBuf;
use time::OffsetDateTime;

pub(crate) fn build_thread_from_stored_thread(thread: &StoredThread, loaded: bool) -> Thread {
    let thread_id = thread.thread_id.to_string();
    Thread {
        id: thread_id.clone(),
        environments: None,
        extra: None,
        session_id: thread_id,
        forked_from_id: thread.forked_from_id.map(|id| id.to_string()),
        parent_thread_id: thread.parent_thread_id.map(|id| id.to_string()),
        preview: thread.preview.clone(),
        ephemeral: false,
        section: thread.section.as_ref().map(|section| v2::ThreadSection {
            id: section.id.clone(),
            name: section.name.clone(),
            appearance: section
                .appearance
                .as_ref()
                .map(|appearance| v2::ThreadSectionAppearance {
                    icon: appearance.icon.clone(),
                    color: appearance.color.clone(),
                }),
        }),
        section_entered_at: thread
            .section_entered_at
            .map(|entered_at| entered_at.timestamp()),
        project_id: thread.project_id.clone(),
        history_mode: thread.history_mode.into(),
        model_provider: thread.model_provider.clone(),
        model: thread.model.clone(),
        reasoning_effort: thread.reasoning_effort.clone(),
        created_at: thread.created_at.timestamp(),
        updated_at: thread.updated_at.timestamp(),
        recency_at: Some(thread.recency_at.timestamp()),
        status: if loaded {
            v2::ThreadStatus::Idle
        } else {
            v2::ThreadStatus::NotLoaded
        },
        path: thread.rollout_path.clone(),
        cwd: absolute_path_or_default(thread.cwd.clone()),
        cli_version: thread.cli_version.clone(),
        originator: thread.originator.clone(),
        source: v2::SessionSource::from(thread.source.clone()),
        can_accept_direct_input: None,
        thread_source: thread.thread_source.clone().map(v2::ThreadSource::from),
        agent_nickname: thread.agent_nickname.clone(),
        agent_role: thread.agent_role.clone(),
        git_info: thread.git_info.clone().map(|git| v2::GitInfo {
            sha: git.commit_hash.map(|sha| sha.0),
            branch: git.branch,
            origin_url: git.repository_url.map(String::from),
        }),
        name: thread.name.clone(),
        daybreak_enabled: thread.daybreak_enabled,
        turns: Vec::new(),
    }
}

pub(crate) fn build_thread_from_snapshot(
    thread_id: ThreadId,
    snapshot: Option<&ThreadConfigSnapshot>,
    path: Option<PathBuf>,
    work_dir: Option<PathBuf>,
    meta: Option<SessionMetaLine>,
    loaded: bool,
) -> Thread {
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let cwd = work_dir
        .map(absolute_path_or_default)
        .or_else(|| snapshot.map(|snap| snap.cwd().clone()))
        .unwrap_or_else(|| resolve_default_cwd_from_path(Path::new(".")));
    let model_provider = snapshot
        .map(|snap| snap.model_provider_id.clone())
        .unwrap_or_else(|| DEFAULT_MODEL_PROVIDER.to_string());
    let cli_version = meta
        .as_ref()
        .map(|meta| meta.meta.cli_version.clone())
        .unwrap_or_default();
    let source = meta
        .as_ref()
        .map(|meta| v2::SessionSource::from(meta.meta.source.clone()))
        .unwrap_or_else(|| v2::SessionSource::from(CoreSessionSource::default()));

    Thread {
        id: thread_id.to_string(),
        environments: snapshot.map(|snapshot| {
            snapshot
                .environment_selections()
                .iter()
                .map(Into::into)
                .collect()
        }),
        extra: None,
        session_id: thread_id.to_string(),
        forked_from_id: None,
        parent_thread_id: snapshot
            .and_then(|snapshot| snapshot.parent_thread_id)
            .map(|id| id.to_string()),
        preview: String::new(),
        ephemeral: snapshot.is_some_and(|snap| snap.ephemeral),
        section: None,
        section_entered_at: None,
        project_id: None,
        history_mode: snapshot
            .map(|snapshot| snapshot.history_mode.into())
            .unwrap_or(v2::ThreadHistoryMode::Legacy),
        model_provider,
        model: snapshot.map(|snapshot| snapshot.model.clone()),
        reasoning_effort: snapshot.and_then(|snapshot| snapshot.reasoning_effort.clone()),
        created_at: now,
        updated_at: now,
        recency_at: Some(now),
        status: if loaded {
            v2::ThreadStatus::Idle
        } else {
            v2::ThreadStatus::NotLoaded
        },
        path,
        cwd,
        cli_version,
        originator: snapshot.and_then(|snapshot| {
            (!snapshot.originator.is_empty()).then(|| snapshot.originator.clone())
        }),
        source,
        can_accept_direct_input: None,
        thread_source: None,
        agent_nickname: meta.as_ref().and_then(|m| m.meta.agent_nickname.clone()),
        agent_role: meta.as_ref().and_then(|m| m.meta.agent_role.clone()),
        git_info: meta.and_then(|meta| {
            meta.git.map(|git| v2::GitInfo {
                sha: git.commit_hash.map(|sha| sha.0),
                branch: git.branch,
                origin_url: git.repository_url.map(String::from),
            })
        }),
        name: None,
        daybreak_enabled: None,
        turns: Vec::new(),
    }
}

pub(super) async fn thread_title_for_context(
    ctx: &JsonRpcContext,
    thread_id: ThreadId,
) -> Option<String> {
    thread_title_by_id(ctx.state_db.as_ref(), thread_id).await
}

pub(super) fn set_thread_name_from_title(thread: &mut Thread, title: String) {
    if title.trim().is_empty() || thread.preview.trim() == title.trim() {
        return;
    }
    thread.name = Some(title);
}

fn resolve_default_cwd_from_path(path: &Path) -> codex_utils_absolute_path::AbsolutePathBuf {
    let fallback = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| path.to_path_buf())
        .join("workspace");
    absolute_path_or_default(fallback)
}

pub(super) fn absolute_path_or_default(
    path: PathBuf,
) -> codex_utils_absolute_path::AbsolutePathBuf {
    codex_utils_absolute_path::AbsolutePathBuf::from_absolute_path(path).unwrap_or_else(|_| {
        codex_utils_absolute_path::AbsolutePathBuf::from_absolute_path(
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
        )
        .unwrap_or_else(|_| {
            codex_utils_absolute_path::AbsolutePathBuf::resolve_path_against_base("/", "/")
        })
    })
}

pub(super) fn map_source_kind(kind: v2::ThreadSourceKind) -> Option<CoreSessionSource> {
    match kind {
        v2::ThreadSourceKind::Cli => Some(CoreSessionSource::Cli),
        v2::ThreadSourceKind::VsCode => Some(CoreSessionSource::VSCode),
        v2::ThreadSourceKind::Exec => Some(CoreSessionSource::Exec),
        v2::ThreadSourceKind::AppServer => Some(CoreSessionSource::Mcp),
        v2::ThreadSourceKind::SubAgent => Some(CoreSessionSource::SubAgent(
            codex_protocol::protocol::SubAgentSource::Other("sub-agent".to_string()),
        )),
        v2::ThreadSourceKind::SubAgentReview => Some(CoreSessionSource::SubAgent(
            codex_protocol::protocol::SubAgentSource::Review,
        )),
        v2::ThreadSourceKind::SubAgentCompact => Some(CoreSessionSource::SubAgent(
            codex_protocol::protocol::SubAgentSource::Compact,
        )),
        v2::ThreadSourceKind::SubAgentThreadSpawn => Some(CoreSessionSource::SubAgent(
            codex_protocol::protocol::SubAgentSource::Other("thread-spawn".to_string()),
        )),
        v2::ThreadSourceKind::SubAgentOther => Some(CoreSessionSource::SubAgent(
            codex_protocol::protocol::SubAgentSource::Other("other".to_string()),
        )),
        v2::ThreadSourceKind::Unknown => Some(CoreSessionSource::Unknown),
    }
}

pub(crate) fn v2_sandbox_policy_from_core(policy: &CoreSandboxPolicy) -> v2::SandboxPolicy {
    v2::SandboxPolicy::from(policy.clone())
}

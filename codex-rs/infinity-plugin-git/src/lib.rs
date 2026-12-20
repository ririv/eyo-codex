//! 移动端插件市场使用的进程内 Git 操作。

#[cfg(target_os = "android")]
mod android_ca;
mod revision;
mod selection;
#[cfg(test)]
mod tests;

use git2::build::{CheckoutBuilder, CloneLocal, RepoBuilder};
use git2::{FetchOptions, ProxyOptions, RemoteCallbacks};
use revision::Revision;
pub use revision::remote_revision;
use selection::Selection;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn git_error(err: git2::Error) -> String {
    format!("Git: {err}")
}

// DNS 或连接建立期间可能没有进度回调。调用方超时后不再接收结果，
// 暂存目录和它的锁由工作线程持有，避免迟到的检出写入已释放的路径。
fn timed<T: Send + 'static>(
    timeout: Duration,
    operation: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("marketplace-git".into())
        .spawn(move || {
            let _ = tx.send(operation());
        })
        .map_err(|err| format!("failed to start Git operation: {err}"))?;
    rx.recv_timeout(timeout).map_err(|err| match err {
        mpsc::RecvTimeoutError::Timeout => format!("Git timed out after {}s", timeout.as_secs()),
        mpsc::RecvTimeoutError::Disconnected => "Git worker exited unexpectedly".to_string(),
    })?
}

fn proxy() -> ProxyOptions<'static> {
    let mut options = ProxyOptions::new();
    options.auto();
    options
}

fn callbacks(timeout: Duration) -> RemoteCallbacks<'static> {
    let mut callbacks = RemoteCallbacks::new();
    let started = Instant::now();
    callbacks.transfer_progress(move |_| started.elapsed() < timeout);
    callbacks.sideband_progress(move |_| started.elapsed() < timeout);
    let mut tried_agent = false;
    callbacks.credentials(move |_, username, allowed| {
        if !tried_agent
            && allowed.is_ssh_key()
            && let Some(username) = username
        {
            tried_agent = true;
            return git2::Cred::ssh_key_from_agent(username);
        }
        Err(git2::Error::from_str("Git authentication required"))
    });
    callbacks
}

fn materialize(
    source: &str,
    destination: &Path,
    revision: Revision<'_>,
    selection: Selection<'_>,
    timeout: Duration,
) -> Result<String, String> {
    #[cfg(target_os = "android")]
    android_ca::prepare(source)?;
    let mut fetch = FetchOptions::new();
    fetch
        .remote_callbacks(callbacks(timeout))
        .proxy_options(proxy());
    // 不先检出默认分支，避免把无关目录或另一个版本写进暂存目录。
    let mut skip = CheckoutBuilder::new();
    skip.dry_run();
    let repo = RepoBuilder::new()
        .clone_local(CloneLocal::None)
        .fetch_options(fetch)
        .with_checkout(skip)
        .clone(source, destination)
        .map_err(git_error)?;
    let oid = revision.local(&repo)?;
    let commit = repo
        .find_object(oid, None)
        .and_then(|object| object.peel_to_commit())
        .map_err(git_error)?;
    if matches!(revision, Revision::Commit(_)) && commit.id() != oid {
        return Err(format!("Git object {oid} is not a commit"));
    }
    let tree = commit.tree().map_err(git_error)?;
    let mut checkout = CheckoutBuilder::new();
    checkout
        .force()
        .disable_filters(true)
        .disable_pathspec_match(true);
    selection.configure(&repo, &tree, &mut checkout)?;
    repo.checkout_tree(tree.as_object(), Some(&mut checkout))
        .map_err(git_error)?;
    repo.set_head_detached(commit.id()).map_err(git_error)?;
    Ok(commit.id().to_string())
}

pub fn clone_marketplace(
    source: &str,
    ref_name: Option<&str>,
    sparse_paths: &[String],
    destination: &Path,
    timeout: Duration,
) -> Result<String, String> {
    materialize(
        source,
        destination,
        Revision::parse(ref_name),
        Selection::Marketplace(sparse_paths),
        timeout,
    )
}

pub fn stage_upgrade<T: Send + 'static>(
    source: &str,
    ref_name: Option<&str>,
    sparse_paths: &[String],
    stage: T,
    path: fn(&T) -> &Path,
    timeout: Duration,
) -> Result<(T, String), String> {
    let source = source.to_owned();
    let ref_name = ref_name.map(str::to_owned);
    let sparse_paths = sparse_paths.to_vec();
    timed(timeout, move || {
        let revision = clone_marketplace(
            &source,
            ref_name.as_deref(),
            &sparse_paths,
            path(&stage),
            timeout,
        )?;
        Ok((stage, revision))
    })
}

pub fn clone_plugin(
    source: &str,
    ref_name: Option<&str>,
    sha: Option<&str>,
    path: Option<&str>,
    destination: &Path,
) -> Result<(), String> {
    let revision = match sha {
        Some(sha) => Revision::pinned(sha)?,
        None => Revision::parse(ref_name),
    };
    materialize(
        source,
        destination,
        revision,
        Selection::Plugin(path),
        Duration::MAX,
    )
    .map(drop)
}

use git2::{Oid, Repository};
use std::time::Duration;

#[derive(Clone, Copy)]
pub(crate) enum Revision<'a> {
    Head,
    Branch(&'a str),
    Tag(&'a str),
    Named(&'a str),
    Commit(Oid),
}

impl<'a> Revision<'a> {
    pub(crate) fn parse(name: Option<&'a str>) -> Self {
        match name {
            None | Some("HEAD") => Self::Head,
            Some(name) => {
                if let Some(branch) = name.strip_prefix("refs/heads/") {
                    Self::Branch(branch)
                } else if let Some(tag) = name.strip_prefix("refs/tags/") {
                    Self::Tag(tag)
                } else if name.len() == 40
                    && let Ok(oid) = Oid::from_str(name)
                {
                    Self::Commit(oid)
                } else {
                    Self::Named(name)
                }
            }
        }
    }

    pub(crate) fn pinned(sha: &'a str) -> Result<Self, String> {
        match Self::parse(Some(sha)) {
            revision @ Self::Commit(_) => Ok(revision),
            _ => Err(format!("invalid Git commit SHA: {sha}")),
        }
    }

    fn resolve(self, lookup: impl Fn(&str) -> Option<Oid>) -> Result<Oid, String> {
        let branch = |name| lookup(&format!("refs/heads/{name}"));
        let tag = |name| {
            lookup(&format!("refs/tags/{name}^{{}}"))
                .or_else(|| lookup(&format!("refs/tags/{name}")))
        };
        let (oid, name) = match self {
            Self::Commit(oid) => return Ok(oid),
            Self::Head => (lookup("HEAD"), "HEAD"),
            Self::Branch(name) => (branch(name), name),
            Self::Tag(name) => (tag(name), name),
            Self::Named(name) => (branch(name).or_else(|| tag(name)), name),
        };
        oid.ok_or_else(|| format!("Git reference not found: {name}"))
    }

    pub(crate) fn local(self, repo: &Repository) -> Result<Oid, String> {
        self.resolve(|name| {
            let local = name.replacen("refs/heads/", "refs/remotes/origin/", 1);
            repo.refname_to_id(&local).ok()
        })
    }
}

/// 检查远端版本，不下载工作树。附注标签使用它指向的提交。
pub fn remote_revision(
    source: &str,
    name: Option<&str>,
    timeout: Duration,
) -> Result<String, String> {
    let revision = Revision::parse(name);
    if let Revision::Commit(id) = revision {
        return Ok(id.to_string());
    }
    let source = source.to_owned();
    let name = name.map(str::to_owned);
    super::timed(timeout, move || {
        advertised_revision(&source, Revision::parse(name.as_deref()), timeout)
    })
}

fn advertised_revision(
    source: &str,
    revision: Revision<'_>,
    timeout: Duration,
) -> Result<String, String> {
    #[cfg(target_os = "android")]
    crate::android_ca::prepare(source)?;
    let mut remote = git2::Remote::create_detached(source).map_err(super::git_error)?;
    let connection = remote
        .connect_auth(
            git2::Direction::Fetch,
            Some(super::callbacks(timeout)),
            Some(super::proxy()),
        )
        .map_err(super::git_error)?;
    let heads = connection.list().map_err(super::git_error)?;
    revision
        .resolve(|name| {
            heads
                .iter()
                .find(|head| head.name() == name)
                .map(git2::RemoteHead::oid)
        })
        .map(|oid| oid.to_string())
}

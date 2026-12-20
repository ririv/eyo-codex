use git2::build::CheckoutBuilder;
use git2::{ObjectType, Repository, Tree};
use std::path::{Component, Path};

pub(crate) enum Selection<'a> {
    Marketplace(&'a [String]),
    Plugin(Option<&'a str>),
}

fn directory(path: &str) -> Result<&Path, String> {
    let path = path
        .strip_prefix("./")
        .unwrap_or(path)
        .trim_end_matches('/');
    if path.is_empty()
        || path.contains('\0')
        || Path::new(path)
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(format!("invalid Git checkout directory: {path}"));
    }
    Ok(Path::new(path))
}

impl Selection<'_> {
    pub(crate) fn configure(
        &self,
        repo: &Repository,
        tree: &Tree<'_>,
        checkout: &mut CheckoutBuilder<'_>,
    ) -> Result<(), String> {
        match self {
            Self::Plugin(None) => (),
            Self::Plugin(Some(path)) => {
                let path = directory(path)?;
                if path != Path::new(".") {
                    require_tree(tree, path)?;
                    checkout.path(path);
                }
            }
            Self::Marketplace(paths) => {
                // Git cone 模式同时保留根目录及各级父目录里的文件，但不展开同级目录。
                for path in *paths {
                    let path = directory(path)?;
                    if path == Path::new(".") {
                        return Ok(());
                    }
                    require_tree(tree, path)?;
                    checkout.path(path);
                    for parent in path.ancestors().skip(1) {
                        let subtree = if parent.as_os_str().is_empty() {
                            tree.clone()
                        } else {
                            repo.find_tree(require_tree(tree, parent)?)
                                .map_err(super::git_error)?
                        };
                        for entry in subtree
                            .iter()
                            .filter(|e| e.kind() == Some(ObjectType::Blob))
                        {
                            let name = entry.name().map_err(super::git_error)?;
                            checkout.path(parent.join(name));
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

fn require_tree(tree: &Tree<'_>, path: &Path) -> Result<git2::Oid, String> {
    let entry = tree.get_path(path).map_err(super::git_error)?;
    if entry.kind() != Some(ObjectType::Tree) {
        return Err(format!("not a Git directory: {}", path.display()));
    }
    Ok(entry.id())
}

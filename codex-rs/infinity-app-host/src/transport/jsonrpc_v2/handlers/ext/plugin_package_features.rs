use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use codex_app_server_protocol::HookEventName;
use codex_skills::parse_skill_frontmatter_metadata;
use serde::Serialize;
use serde_json::Value;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PackageFeatures {
    pub(super) has_skills: bool,
    pub(super) has_mcp: bool,
    pub(super) has_background: bool,
    pub(super) has_hooks: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PackageContents {
    skills: Vec<PackageSkill>,
    unreadable_skills: usize,
    mcp_servers: Vec<String>,
    hook_events: Vec<HookEventName>,
    app_extensions: Vec<PackageExtension>,
}

#[derive(Serialize)]
struct PackageSkill {
    name: String,
    description: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum PackageExtension {
    BackgroundImage,
}

pub(super) fn read_contents(
    roots: &[PathBuf],
    mcp_servers: Vec<String>,
    hook_events: Vec<HookEventName>,
    has_background: bool,
) -> anyhow::Result<PackageContents> {
    let mut skills = Vec::new();
    let mut unreadable_skills = 0;
    for directory in roots {
        if !is_skills_dir(directory)? {
            continue;
        }
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let path = entry.path().join("SKILL.md");
            if !fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
                continue;
            }
            match fs::read_to_string(path).ok().and_then(|document| {
                parse_skill_frontmatter_metadata(&document, || {
                    entry.file_name().to_string_lossy().into_owned()
                })
                .ok()
            }) {
                Some(metadata) => skills.push(PackageSkill {
                    name: metadata.name,
                    description: metadata.description,
                }),
                None => unreadable_skills += 1,
            }
        }
    }
    skills.sort_by(|a, b| a.name.cmp(&b.name).then(a.description.cmp(&b.description)));
    Ok(PackageContents {
        skills,
        unreadable_skills,
        mcp_servers,
        hook_events,
        app_extensions: if has_background {
            vec![PackageExtension::BackgroundImage]
        } else {
            Vec::new()
        },
    })
}

fn is_skills_dir(path: &Path) -> std::io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

impl PackageContents {
    pub(super) fn features(&self) -> PackageFeatures {
        PackageFeatures {
            has_skills: !self.skills.is_empty(),
            has_mcp: !self.mcp_servers.is_empty(),
            has_background: !self.app_extensions.is_empty(),
            has_hooks: !self.hook_events.is_empty(),
        }
    }
}

pub(super) fn read_package_json(path: &Path) -> anyhow::Result<Option<Value>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    anyhow::ensure!(metadata.is_file(), "插件清单不是普通文件");
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() <= 1024 * 1024, "插件清单超过 1 MiB");
    Ok(Some(serde_json::from_slice(&bytes)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lists_multiple_declared_package_components_without_loading_them() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        for (directory, name, description) in
            [("a-folder", "alpha", "Alpha"), ("b-folder", "beta", "Beta")]
        {
            let skill = root.path().join("skills").join(directory);
            fs::create_dir_all(&skill)?;
            fs::write(
                skill.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: {description}\n---\n"),
            )?;
        }
        let contents = read_contents(
            &[root.path().join("skills")],
            vec!["demo-a".into(), "demo-b".into()],
            vec![HookEventName::PreToolUse],
            true,
        )?;
        assert_eq!(
            serde_json::to_value(contents)?,
            json!({
                "skills": [{"name": "alpha", "description": "Alpha"}, {"name": "beta", "description": "Beta"}],
                "unreadableSkills": 0,
                "mcpServers": ["demo-a", "demo-b"],
                "hookEvents": ["preToolUse"],
                "appExtensions": ["backgroundImage"],
            })
        );
        Ok(())
    }

    #[test]
    fn detects_portable_and_client_features_independently() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let skill = root.path().join("skills/draft");
        fs::create_dir_all(&skill)?;
        let roots = [root.path().join("skills")];
        assert!(
            !read_contents(&roots, vec![], vec![], false)?
                .features()
                .has_skills
        );
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: draft\ndescription: Draft\n---\n",
        )?;
        let features = read_contents(&roots, vec![], vec![], false)?.features();
        assert!(features.has_skills);
        assert!(!features.has_mcp);
        assert!(!features.has_background);
        let features = read_contents(
            &roots,
            vec!["hello".into()],
            vec![HookEventName::Stop],
            true,
        )?
        .features();
        assert!(features.has_mcp);
        assert!(features.has_background);
        assert!(features.has_hooks);
        Ok(())
    }
}

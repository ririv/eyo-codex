use crate::global_state::GLOBAL_STATE;
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Register the Electron bundle on the fresh app-server, before accepting any client.
pub fn register(root: PathBuf) -> Result<()> {
    ensure!(
        root.is_absolute() && root.is_dir(),
        "无效的前端技能目录：{}",
        root.display()
    );
    let state = GLOBAL_STATE.lock().expect("宿主锁未中毒");
    let state = state.as_ref().context("宿主尚未初始化")?;
    let registered = root.clone().try_into()?;
    state
        .jsonrpc_state
        .frontend_skills
        .set(root)
        .map_err(|_| anyhow::anyhow!("前端技能目录已注册"))?;
    state
        .thread_manager
        .skills_service()
        .set_extra_roots(vec![registered]);
    Ok(())
}

pub(crate) fn include_in_extra_roots(params: &mut Value, root: &Path) {
    // 客户端可以替换自己的额外目录，但不可卸载应用自带的只读资源。
    // 非法请求保持原样，让上游返回它自己的参数错误。
    let Some(roots) = params.get_mut("extraRoots").and_then(Value::as_array_mut) else {
        return;
    };
    let root = serde_json::to_value(root).expect("前端技能目录可序列化");
    if !roots.contains(&root) {
        roots.push(root);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn preserves_client_roots_but_cannot_remove_or_duplicate_the_bundled_root() {
        let base = std::env::temp_dir();
        let root = base.join("frontend-skills");
        let other = base.join("another-skill-root");
        for (mut params, expected) in [
            (json!({"extraRoots": []}), json!({"extraRoots": [root]})),
            (
                json!({"extraRoots": [other]}),
                json!({"extraRoots": [other, root]}),
            ),
            (
                json!({"extraRoots": [root, other]}),
                json!({"extraRoots": [root, other]}),
            ),
            (json!({"extraRoots": false}), json!({"extraRoots": false})),
        ] {
            include_in_extra_roots(&mut params, &root);
            assert_eq!(params, expected);
        }
    }
}

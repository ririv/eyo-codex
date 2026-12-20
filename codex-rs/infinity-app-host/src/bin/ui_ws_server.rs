use std::env;
use std::io::Write;
use std::path::PathBuf;

use anyhow::Context;
use infinity_app_host::global_state::init_global_state_async;
use infinity_app_host::ui_ws_server::start_ui_ws_server;

fn prepare_eyo_home() -> anyhow::Result<PathBuf> {
    let home = match env::var_os("EYO_HOME") {
        Some(path) => {
            anyhow::ensure!(
                !path.to_string_lossy().trim().is_empty(),
                "EYO_HOME 不能为空"
            );
            std::path::absolute(path)?
        }
        None => env::home_dir()
            .ok_or_else(|| anyhow::anyhow!("无法确定用户主目录，请设置 EYO_HOME"))?
            .join(".eyo"),
    };
    std::fs::create_dir_all(&home)
        .with_context(|| format!("无法创建 Eyo 数据目录：{}", home.display()))?;
    Ok(home)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let frontend_skills = env::var_os("FRONTEND_SKILLS_DIR").map(PathBuf::from);
    let eyo_home = prepare_eyo_home()?;
    init_global_state_async(eyo_home)
        .await
        .context("无法初始化 Eyo")?;

    if let Some(root) = frontend_skills
        && let Err(error) = infinity_app_host::platform::desktop::frontend_skills::register(root)
    {
        let _ = writeln!(
            std::io::stderr(),
            "failed to register frontend skills: {error:#}"
        );
        std::process::exit(1);
    }
    let bind_addr = env::var("CODEX_UI_WS_BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:0".to_string());
    match start_ui_ws_server(bind_addr) {
        Ok(addr) => {
            let mut stdout = std::io::stdout();
            let _ = writeln!(stdout, "{addr}");
            let _ = stdout.flush();
        }
        Err(err) => {
            let _ = writeln!(std::io::stderr(), "failed to start ui ws server: {err}");
            std::process::exit(1);
        }
    }

    std::thread::park();
    Ok(())
}

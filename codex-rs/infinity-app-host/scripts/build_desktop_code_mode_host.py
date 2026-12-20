import argparse
import importlib
import os
import subprocess
import sys
from pathlib import Path


SCRIPT_PATH = Path(__file__).resolve()
CODEX_REPO_ROOT = SCRIPT_PATH.parents[3]
CODEX_RS_ROOT = CODEX_REPO_ROOT / "codex-rs"

os.environ.setdefault("CODEX_REPO_ROOT", str(CODEX_REPO_ROOT))
sys.path.insert(0, str(CODEX_REPO_ROOT))

targets = importlib.import_module("scripts.codex_package.targets")
v8 = importlib.import_module("scripts.codex_package.v8")


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    if args.release and args.check:
        parser.error("--release 与 --check 不能同时使用")

    target = targets.TARGET_SPECS[targets.default_target()]
    env = {**os.environ, **v8.resolve_codex_v8_cargo_env(target)}
    cargo_action = "check" if args.check else "build"
    commands = [
        [
            "cargo",
            cargo_action,
            "-p",
            "infinity-app-host",
            "--bin",
            "ui_ws_server",
            "--features",
            "desktop",
        ],
        [
            "cargo",
            cargo_action,
            "-p",
            "codex-code-mode-host",
            "--bin",
            "codex-code-mode-host",
        ],
    ]
    for command in commands:
        if args.release:
            command.append("--release")
        subprocess.run(command, cwd=CODEX_RS_ROOT, env=env, check=True)


if __name__ == "__main__":
    main()

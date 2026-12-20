#!/usr/bin/env python3
"""Read the exact rusty_v8 crate version selected by Cargo.lock."""

from pathlib import Path
import tomllib


cargo_lock = Path(__file__).resolve().parents[2] / "Cargo.lock"
with cargo_lock.open("rb") as lock_file:
    lock_data = tomllib.load(lock_file)

versions = {
    package["version"]
    for package in lock_data["package"]
    if package.get("name") == "v8"
}

if len(versions) != 1:
    raise SystemExit(
        f"Expected exactly one v8 package in {cargo_lock}, found: {sorted(versions)}"
    )

print(versions.pop())

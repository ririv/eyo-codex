#!/bin/bash
set -e

JUSTFILE_PATH="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/justfile"
just -f "$JUSTFILE_PATH" android-update

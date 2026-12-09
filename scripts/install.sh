#!/bin/bash

set -euo pipefail

script_dir="$(dirname -- "${BASH_SOURCE[0]}")"
if [[ $# -eq 1 && $1 == --prebuilt ]]; then
    exec bash "$script_dir/install-release.sh"
fi
if [[ $# -ne 0 ]]; then
    printf 'Usage: %s [--prebuilt]\n' "${0##*/}" >&2
    exit 1
fi

cd -- "$script_dir/.."

export FOCUS_LOCAL_BUILD_TIMESTAMP
FOCUS_LOCAL_BUILD_TIMESTAMP="$(python3 -c 'from datetime import datetime, timezone; print(datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%S%fZ"))')"

destination="${HOME:?HOME must be set}/.local/share/focus-editor"
if [[ $(uname -s) == Darwin ]]; then
    destination="$HOME/Library/Application Support/focus-editor"
fi
printf 'Installing editor and addons into %s\n' "$destination"

cargo build --locked --release --bins --target-dir target

install -d "$destination/bin"
install -m 755 target/release/focus-editor "$destination/bin/focus-editor"
install -m 755 target/release/focus-editor-server "$destination/bin/focus-editor-server"

# Build every source addon and install its manifest, executable, icon, and legal files.
python3 scripts/addons.py --release --install --data-root "$destination"

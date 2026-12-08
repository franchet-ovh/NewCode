#!/bin/bash

set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."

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

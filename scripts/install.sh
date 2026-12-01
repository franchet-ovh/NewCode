#!/bin/bash

set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."

destination="${HOME:?HOME must be set}/.local/share/focus-editor"

cargo build --release --bins --target-dir target

install -d "$destination/bin"
install -m 755 target/release/focus-editor "$destination/bin/focus-editor"
install -m 755 target/release/focus-editor-server "$destination/bin/focus-editor-server"

# Build every source addon and install its manifest, executable, icon, and legal files.
python3 scripts/addons.py --release --install --data-root "$destination"

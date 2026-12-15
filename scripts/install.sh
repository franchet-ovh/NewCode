#!/bin/bash

set -euo pipefail

script_dir="$(dirname -- "${BASH_SOURCE[0]}")"
usage_error() {
    printf '%s\nUsage: %s [--prebuilt | --container-target <triple> [--container-target <triple> ...]]\n' "$1" "${0##*/}" >&2
    exit 1
}

prebuilt=false
container_targets=()
while [[ $# -gt 0 ]]; do
    case "$1" in
        --prebuilt)
            "$prebuilt" && usage_error '--prebuilt may only be specified once.'
            prebuilt=true
            shift
            ;;
        --container-target)
            case "${2-}" in
                aarch64-unknown-linux-musl|x86_64-unknown-linux-musl) ;;
                *) usage_error '--container-target requires aarch64-unknown-linux-musl or x86_64-unknown-linux-musl.' ;;
            esac
            if [[ " ${container_targets[*]-} " != *" $2 "* ]]; then
                container_targets+=("$2")
            fi
            shift 2
            ;;
        *) usage_error "Unknown argument: $1" ;;
    esac
done
if "$prebuilt"; then
    [[ -z "${container_targets[*]-}" ]] || usage_error '--prebuilt cannot be combined with --container-target.'
    exec bash "$script_dir/install-release.sh"
fi

cd -- "$script_dir/.."

container_args=()
if [[ -n "${container_targets[*]-}" ]]; then
    if ! zig version >/dev/null 2>&1; then
        printf 'Container addons require Zig on PATH. Install Zig and retry.\n' >&2
        exit 1
    fi
    if ! cargo zigbuild --help >/dev/null 2>&1; then
        printf 'Container addons require cargo-zigbuild. Run cargo install --locked cargo-zigbuild and retry.\n' >&2
        exit 1
    fi
    if ! installed_targets="$(rustup target list --installed)"; then
        printf 'Container addons require rustup to check the installed Rust targets. Set up a Rust toolchain with rustup and retry.\n' >&2
        exit 1
    fi
    for target in "${container_targets[@]}"; do
        if ! grep -Fxq -- "$target" <<< "$installed_targets"; then
            printf 'Missing Rust target %s. Run rustup target add %s and retry.\n' "$target" "$target" >&2
            exit 1
        fi
        container_args+=(--container-target "$target")
    done
fi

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

if [[ -n "${container_targets[*]-}" ]]; then
    python3 scripts/addons.py "${container_args[@]}" --data-root "$destination"
fi

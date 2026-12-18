#!/usr/bin/env bash
# Install the latest published release's editor/server binaries, without addons.
set -euo pipefail

die() {
    printf 'Error: %s\n' "$*" >&2
    exit 1
}

if [[ $# -gt 0 ]]; then
    if [[ $# -eq 1 && ( $1 == --help || $1 == -h ) ]]; then
        printf '%s\n' \
            'Install the latest stable Focus Editor release on Linux or macOS (amd64 or arm64).' \
            'Destination: $HOME/.local/share/focus-editor/bin.' \
            'Installs focus-editor and focus-editor-server only; addons are untouched.' \
            'Requires: bash, curl, jq, tar, and sha256sum (Linux) or shasum (macOS).'
        exit 0
    fi
    die 'Usage: install-release.sh [--help]'
fi

system=$(uname -s)
machine=$(uname -m)
case "$machine" in
    x86_64 | amd64) architecture=amd64 ;;
    aarch64 | arm64) architecture=arm64 ;;
    *) die "Unsupported architecture: $machine. Available: amd64 and arm64." ;;
esac

case "$system" in
    Linux)
        platform="linux-$architecture"
        legacy_checksums=SHA256SUMS
        verify_checksum=(sha256sum --check --status)
        payload=''
        replace=(mv -fT)
        ;;
    Darwin)
        platform="macos-$architecture"
        legacy_checksums=SHA256SUMS-macos
        verify_checksum=(shasum -a 256 --check)
        payload='Focus Editor.app/Contents/MacOS/'
        replace=(mv -f)
        ;;
    *) die "Unsupported operating system: $system. Available: Linux and macOS." ;;
esac

for command in curl jq tar "${verify_checksum[0]}" install mktemp awk tr mv mkdir rm; do
    command -v "$command" >/dev/null 2>&1 || die "Required command not found: $command"
done
: "${HOME:?HOME must be set}"
destination="$HOME/.local/share/focus-editor/bin"
repository='https://github.com/franchet-ovh/NewCode'
work_dir=$(mktemp -d "${TMPDIR:-/tmp}/focus-editor-release.XXXXXX")
install_stage=''
cleanup() {
    rm -rf -- "$work_dir"
    if [[ -n $install_stage ]]; then rm -rf -- "$install_stage"; fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' HUP TERM

download() {
    curl --fail --silent --show-error --location \
        --proto '=https' --proto-redir '=https' \
        --retry 3 --connect-timeout 15 --output "$2" "$1"
}

printf 'Finding the latest release for %s…\n' "$platform"
download 'https://api.github.com/repos/franchet-ovh/NewCode/releases/latest' "$work_dir/release.json"
tag=$(jq -er '.tag_name | select(type == "string" and length > 0)' "$work_dir/release.json") \
    || die 'GitHub did not return a valid latest release.'
# Independent addon releases must never become editor download candidates.
if [[ "$tag" == addon_* ]]; then
    page=1
    while :; do
        download "https://api.github.com/repos/franchet-ovh/NewCode/releases?per_page=100&page=$page" "$work_dir/releases.json"
        jq -e 'type == "array"' "$work_dir/releases.json" >/dev/null || die 'Invalid release list.'
        if jq -e '[.[] | select(.draft != true and .prerelease != true) | select(.tag_name | test("^v?[0-9]+\\.[0-9]+\\.[0-9]+$"))] | .[0] // empty' \
            "$work_dir/releases.json" > "$work_dir/editor.json"; then
            mv "$work_dir/editor.json" "$work_dir/release.json"
            tag=$(jq -er '.tag_name' "$work_dir/release.json")
            break
        fi
        [[ $(jq 'length' "$work_dir/releases.json") -eq 100 && $page -lt 100 ]] || die 'No stable editor release found.'
        page=$((page + 1))
    done
fi
safe_tag=$(printf '%s' "$tag" | LC_ALL=C tr -c 'A-Za-z0-9._-' '-')
archive="focus-editor-${safe_tag}-${platform}.tar.gz"
asset_url() {
    jq -er --arg name "$1" \
        '[.assets[] | select(.name == $name)] | select(length == 1) | .[0].browser_download_url | select(type == "string" and length > 0)' \
        "$work_dir/release.json"
}
archive_url=$(asset_url "$archive") \
    || die "Latest release $tag has no $platform binary archive. Its release build may still be running: $repository/releases/tag/$tag"
checksums_url=$(asset_url "SHA256SUMS-$platform") \
    || checksums_url=$(asset_url "$legacy_checksums") \
    || die "Latest release $tag has no checksums for $platform. Its architecture build may still be running."

printf 'Downloading %s…\n' "$archive"
download "$archive_url" "$work_dir/$archive"
download "$checksums_url" "$work_dir/SHA256SUMS"
awk -v name="$archive" '
    $2 == name || $2 == "*" name { print; count++ }
    END { if (count != 1) exit 1 }
' "$work_dir/SHA256SUMS" > "$work_dir/selected-checksum" \
    || die "SHA256SUMS must contain exactly one checksum for $archive."
(cd "$work_dir" && "${verify_checksum[@]}" selected-checksum >/dev/null) \
    || die 'Archive checksum verification failed; existing binaries were not changed.'

mkdir "$work_dir/unpacked"
tar -xzf "$work_dir/$archive" -C "$work_dir/unpacked" \
    --no-same-owner --no-same-permissions "${payload}focus-editor" "${payload}focus-editor-server" \
    || die 'Release archive does not contain both required binaries.'
for binary in focus-editor focus-editor-server; do
    [[ -f "$work_dir/unpacked/$payload$binary" && ! -L "$work_dir/unpacked/$payload$binary" ]] \
        || die "Release archive does not contain a regular file for $binary."
    [[ ! -d "$destination/$binary" ]] || die "Cannot replace directory: $destination/$binary"
done

mkdir -p -- "$destination"
install_stage=$(mktemp -d "$destination/.install.XXXXXX")
for binary in focus-editor focus-editor-server; do
    install -m 755 -- "$work_dir/unpacked/$payload$binary" "$install_stage/$binary"
done
for binary in focus-editor focus-editor-server; do
    # Rename on the destination filesystem, allowing updates to running binaries.
    "${replace[@]}" -- "$install_stage/$binary" "$destination/$binary"
done

printf 'Installed %s to %s\n' "$tag" "$destination"
printf 'Add this directory to PATH if needed:\n  export PATH="$HOME/.local/share/focus-editor/bin:$PATH"\n'

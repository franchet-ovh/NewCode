#!/usr/bin/env bash
# Shared setup for upstream builder containers and host Docker smoke jobs.
set -euo pipefail

target=$1
component=$2
builder=$3
privilege=()
if [ "$(id -u)" != 0 ]; then privilege=(sudo); fi
packages=(ca-certificates curl git python3 file pkg-config xz-utils binutils zsh)
if [ "$component" = editor ] && [[ "$target" == *-linux-* ]]; then
    packages+=(build-essential libx11-dev libxkbcommon-dev libxkbcommon-x11-dev
               libwayland-dev libegl1-mesa-dev libgl1-mesa-dev libxcursor-dev
               libxi-dev libxrandr-dev fonts-dejavu-core)
fi
if [[ "$target" == *-musl ]]; then packages+=(musl-tools); fi
"${privilege[@]}" apt-get update
"${privilege[@]}" env DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "${packages[@]}"

export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
export PATH="$CARGO_HOME/bin:$PATH"
if ! command -v rustup >/dev/null 2>&1; then
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs -o "$RUNNER_TEMP/rustup-init.sh"
    sh "$RUNNER_TEMP/rustup-init.sh" -y --profile minimal --default-toolchain none
fi
rust_version=$(python3 -c 'import runpy; print(runpy.run_path("scripts/ci/image.py")["RUST_VERSION"])')
rustup toolchain install "$rust_version" --profile minimal --component rustfmt --component clippy
rustup default "$rust_version"
rustup target add "$target"
host=$(rustc -vV | sed -n 's/^host: //p')
if [[ "$host" != *-unknown-linux-gnu ]] || [ "${host%%-*}" != "${target%%-*}" ]; then
    echo "Tests and cross-builds require a matching Linux CPU host: $host -> $target" >&2
    exit 1
fi
# Preserve the image's Cargo linker configuration, but override its default musl
# target for host tools (cargo install, catalog validation, and binary inspection).
{
    echo "CARGO_HOME=$CARGO_HOME"
    echo "CARGO_BUILD_TARGET=$host"
} >> "$GITHUB_ENV"
echo "$CARGO_HOME/bin" >> "$GITHUB_PATH"
if [[ "$target" == *-apple-darwin ]]; then
    if [ "$builder" != true ]; then
        echo 'Darwin cross-compilation requires the upstream builder image.' >&2
        exit 1
    fi
    case "$target" in
        x86_64-*) cc=o64-clang; cxx=o64-clang++ ;;
        aarch64-*) cc=oa64-clang; cxx=oa64-clang++ ;;
    esac
    command -v "$cc"
    command -v "$cxx"
    sdk=$(find /usr/local/osxcross/target/SDK -maxdepth 1 -type d -name 'MacOSX*.sdk' -print -quit)
    test -n "$sdk"
    key=${target//-/_}
    {
        echo "CC_$key=$cc"
        echo "CXX_$key=$cxx"
        echo "CARGO_TARGET_${key^^}_LINKER=$cc"
        echo "SDKROOT=$sdk"
        echo 'MACOSX_DEPLOYMENT_TARGET=11.0'
    } >> "$GITHUB_ENV"
elif [[ "$target" == *-musl ]] && [ "$builder" != true ]; then
    key=${target//-/_}
    {
        echo "CC_$key=musl-gcc"
        echo "CARGO_TARGET_${key^^}_LINKER=musl-gcc"
    } >> "$GITHUB_ENV"
fi

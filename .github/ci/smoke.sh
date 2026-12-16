#!/usr/bin/env bash
set -euo pipefail

# Do not rely on HOME: GitHub job containers replace it for action steps.
test "$(rustc --version | awk '{print $2}')" = "$FOCUS_CI_RUST_VERSION"
cargo --version
cargo fmt --version
cargo clippy --version
zig version
cargo zigbuild --version
python3 -c 'import sys; assert sys.version_info >= (3, 11)'
git --version
gh --version
pkg-config --exists x11 xkbcommon xkbcommon-x11 wayland-client egl gl
native=$(rustc -vV | sed -n 's/^host: //p')
portable=${native/-gnu/-musl}
rustup target list --installed | grep -Fx "$portable"
smoke_dir=$(mktemp -d)
trap 'rm -rf "$smoke_dir"' EXIT
printf '%s\n' 'fn main() { println!("CI toolchain works"); }' > "$smoke_dir/main.rs"
rustc --edition=2024 "$smoke_dir/main.rs" -o "$smoke_dir/native"
"$smoke_dir/native"
rustc --edition=2024 --target "$portable" -C linker=musl-gcc "$smoke_dir/main.rs" -o "$smoke_dir/portable"
"$smoke_dir/portable"
file "$smoke_dir/portable"

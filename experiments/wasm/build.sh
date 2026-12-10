#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/../.."

rust_toolchain=1.100.1
bindgen_version=$(python3 -c 'import tomllib; print(next(p["version"] for p in tomllib.load(open("Cargo.lock", "rb"))["package"] if p["name"] == "wasm-bindgen"))')
if [[ "$(wasm-bindgen --version)" != "wasm-bindgen $bindgen_version" ]]; then
    echo "Install the wasm-bindgen CLI matching Cargo.lock" >&2
    echo "cargo +$rust_toolchain install --locked wasm-bindgen-cli --version $bindgen_version" >&2
    exit 1
fi

cargo +"$rust_toolchain" build --locked --release --target wasm32-unknown-unknown \
    --example focus-wasm --features wasm-demo --target-dir target
mkdir -p dist/wasm
wasm-bindgen --target web --no-typescript --out-dir dist/wasm --out-name focus_wasm \
    target/wasm32-unknown-unknown/release/examples/focus_wasm.wasm
cp experiments/wasm/{index.html,sample.txt,README.md} dist/wasm/
cp LICENSE dist/wasm/

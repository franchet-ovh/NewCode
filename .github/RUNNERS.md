# Workflow runners

All component jobs use Linux runners with the pinned public
`joseluisq/rust-linux-darwin-builder` image:

| Target | Runner | Tests |
| --- | --- | --- |
| Linux amd64 (GNU and musl) | `ubuntu-24.04` | Execute natively |
| Linux arm64 (GNU and musl) | `ubuntu-24.04-arm` | Execute natively |
| macOS Intel | `ubuntu-24.04` | Cross-compile only |
| macOS Apple Silicon | `ubuntu-24.04-arm` | Cross-compile only |

`scripts/release/addon_release.py` defines the component build matrix.
`scripts/ci/image.py` pins the multi-architecture Bookworm-based image by digest
and the repository Rust version. The image's bundled Rust is upgraded during
setup. The `component-checks` action preserves upstream linker configuration,
installs project dependencies and pinned Zig, and rejects mismatched CPU hosts.
Explicit host targets keep packaging tools executable on Linux despite the
image's default musl target and Darwin cross-compilation settings.

There are no macOS runners or repository CI image publication jobs. Darwin
compilation, static checks, Linux ad-hoc signing, and packaging must succeed
before that architecture can publish. Runtime macOS tests and Apple's signature
verification are not performed. Linux GNU and musl tests execute natively;
Docker integration smoke tests stay on host runners for correct bind mounts.

The `git-workspace` action trusts only the current `GITHUB_WORKSPACE` checkout.
Builder jobs explicitly set `CARGO_HOME=/root/.cargo` and
`RUSTUP_HOME=/root/.rustup`; GitHub action containers may use another `HOME`.
Caches include the builder/toolchain setup, component, target, and profile.
Bounded phases upload process diagnostics and build timing reports on failure.

Workflow edits take effect after being merged; rerunning an older workflow does
not update its runner selection or image pin.

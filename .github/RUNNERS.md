# Workflow runners

Component checks and releases use native GitHub-hosted runners:

| Target | Runner |
| --- | --- |
| Linux amd64 (GNU and musl) | `ubuntu-24.04` |
| Linux arm64 (GNU and musl) | `ubuntu-24.04-arm` |
| macOS Intel | `macos-15-intel` |
| macOS Apple Silicon | `macos-15` |

`scripts/release/addon_release.py` defines the component build matrix. The
`component-checks` composite action shares project selection, toolchain setup,
formatting, Clippy, tests, and release builds. It rejects a runner whose native
Rust host differs from the requested target. macOS tests and release builds
retain bounded execution and upload hang diagnostics and build timings.

Linux component jobs reuse the recipe-versioned, multi-architecture GHCR image
defined in `ci/Dockerfile`. `scripts/ci/image.py` resolves the matching public
image to an immutable digest; unavailable images fall back to ordinary setup.
`ci-image.yml` publishes the image only from main, after native GNU and musl
smoke checks pass on both architectures. Docker integration smoke tests run
directly on the host runners.

The `git-workspace` composite action trusts only the current `GITHUB_WORKSPACE`
checkout and verifies repository discovery. Action and shell containers can use
different users and home directories, so checkout's temporary Git configuration
may not cover later shell steps.

Workflow edits take effect after being merged; rerunning an older workflow does
not update its runner selection.

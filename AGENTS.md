# Repository guidance

## Work efficiently
- Start with `git status --short` and the relevant diff; preserve unrelated changes.
- Use scoped `rg` searches and bounded file reads. Exclude generated `target/`, `dist/`, caches, and `.git/` unless investigating their contents.
- Batch independent reads, reuse findings, and avoid repeated scans or large output dumps.
- Read only relevant README/PRODUCT sections; consult manifests and CI for current versions and requirements.
- Make the smallest complete change. Avoid unrelated refactors, dependency upgrades, and speculative abstractions.
- Use one agent unless delegation is requested. Ask only about consequential ambiguities; resolve discoverable facts yourself.
- Keep updates brief. Report the result, validation, and material limitations without repeating the plan or tool output.

## Navigation
- `src/editor/`: UI, documents, workspace/container transitions, tab persistence; tests in `src/editor/tests/` and feature modules.
- `src/browser/`, `src/server/`: shared sessions, native/browser presentation, remote gateway.
- `src/addons/`: discovery, installation, catalogs, processes, container package caching.
- `src/dev_container/`: Compose and existing-container attachment; `src/app_paths.rs`: application data paths.
- `src/updates/`: editor downloads and next-startup replacement.
- `addons/*/`: independently built addons; `crates/`: shared SDK, support, and language code.
- `scripts/release/`: packaging/installers; `scripts/ci/changes.py`: affected projects and consumers. See `README.md` for commands and `PRODUCT.md` for behavior.

## Validate proportionately
- Editor: `cargo test --locked --lib <filter>`; compile changed entrypoints with `cargo check --locked --bins` when needed.
- Independent crate/addon: `cargo test --locked --manifest-path <path>/Cargo.toml --target-dir target`.
- Formatting: `cargo fmt --all -- --check`; independent projects also need their own `--manifest-path`.
- Python tooling: `python3 -m unittest discover -s scripts/release -p 'test_<area>.py'`; CI tooling uses `scripts/ci`.
- Shell: `bash -n <script>`. Finish with `git diff --check`.
- Broaden tests for shared dependencies or cross-component changes. Reuse passing checks unless subsequent changes invalidate them. Documentation-only changes need no compilation.

## Preserve invariants
- Protect unsaved edits and addon data; keep blocking work off the UI thread and reject stale background results.
- Use the central application-path resolver. Container addons require matching host-addon versions and container-target musl packages, independently of host architecture.
- Do not run installers, release builds, or publish artifacts unless requested or necessary for the task. Never claim unrun checks passed.

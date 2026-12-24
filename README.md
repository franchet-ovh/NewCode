# Focus Editor

A compact Rust editor for Linux and macOS on Intel and Apple Silicon. Opens in a native desktop window by default; use `--browser` for a dedicated Chromium app window. Browse projects, edit source files, review Git changes, and work with a shell, Codex, and OpenCode.

Licensed under the [Apache License 2.0](LICENSE).

## Release downloads

To install only the editor and server from the latest stable GitHub release on
Linux amd64 or arm64, or macOS 11 or newer on Intel or Apple Silicon, run:

```sh
bash scripts/install.sh --prebuilt
```

The `--prebuilt` flag skips compilation and runs `scripts/install-release.sh`.
Running `bash scripts/install.sh` builds from source.

The installer requires `curl`, `jq`, `tar`, and a checksum tool (`sha256sum` on
Linux or `shasum` on macOS). It verifies the release checksum and installs `focus-editor` and
`focus-editor-server` into `$HOME/.local/share/focus-editor/bin`. On macOS, it
extracts both commands from the release's app bundle. Add this directory to
`PATH` if needed. If the latest release's assets have not finished uploading,
rerun the installer after its build
completes.

The editor checks for editor and addon updates in the background at startup and
every 24 hours. New stable editor packages for the running OS and architecture
are downloaded and checksum-verified automatically. **Updates** in the menu shows
the result and offers a manual retry; the status bar reports when an update is
ready. Close and launch the editor to use it. A browser page reload does not
restart the editor process.

Updates replace the binaries where they are installed, following executable
symlinks to their targets and preserving the links. The editor and companion
server are updated together; running sessions continue until restarted. macOS
updates use already-published tar.gz archives and replace the installed app bundle.
Versions that look for DMGs require a one-time manual upgrade using the first macOS
tar.gz release. Update checks never trigger release builds. The installation
directories must be
writable; failures leave the existing installation available and the Updates
menu provides a manual download link. Source-build binaries are also eligible
when a newer published version exists.

A dot on the **Addons** activity icon means an installed addon has a newer
compatible published package. The Addons list shows the workspace release,
installed default, and compatible catalog version. Update installs the new
default while the workspace keeps running its current release. Restart on the
addon row to use the default. Addon details list installed releases and let you
clean up unused versions while preserving addon data. Update checks use the
machine running the editor, including when its UI is viewed through a remote browser.

Publishing a GitHub release (including a prerelease) builds the tagged source and attaches:

- `focus-editor-<tag>-linux-amd64.tar.gz`
- `focus-editor-<tag>-linux-arm64.tar.gz`
- `focus-editor-<tag>-macos-amd64.tar.gz` (Intel)
- `focus-editor-<tag>-macos-arm64.tar.gz` (Apple Silicon)
- `SHA256SUMS` (Linux) and `SHA256SUMS-macos` (macOS)

Linux GNU binaries target Ubuntu 24.04 (glibc 2.39 or newer) and are built in a pinned Debian Bookworm cross-builder. The default native window requires an X11 or Wayland desktop and working OpenGL/EGL libraries. Explicit browser mode (`--browser`) requires installed Chromium or Google Chrome with WebGL 2 and a working browser sandbox. Both modes use the same dynamically linked executable; run `ldd focus-editor` to identify missing runtime libraries. A desktop portal provides native file dialogs. Extract the archive and install both executables with `install -m 755 focus-editor focus-editor-server ~/.local/bin/` after creating that directory.

Editor archives contain only the editor/server and installation/legal files. The source installer (`bash scripts/install.sh`) builds the editor/server and every source-tree addon in release mode. Each run stamps its binaries with one UTC build identifier such as `0.8.2+local.20261208T143052123456Z`. The base versions in the repository are used for compatibility and update checks. Its installation root is `~/.local/share/focus-editor` on Linux and `~/Library/Application Support/focus-editor` on macOS, matching the editor's application data directory. It installs binaries into `<root>/bin` and addons, including their `addon.toml` manifests, into `<root>/addons/<id>`, and prints the selected root. Open **Addons** in the activity bar to install independently released addons. Each addon release provides its own Linux amd64/arm64 and macOS Intel/Apple Silicon tar.gz archives, per-platform catalogs, combined `addons.json`, and `SHA256SUMS`. Installing or updating an addon preserves its data.

HTTPS requests from the editor and bundled Rust addons trust the system certificate store. On Linux, install your distribution's `ca-certificates` package and add any corporate proxy CA to that store. Restart the editor after updating certificates. To select a PEM CA bundle explicitly, launch with `SSL_CERT_FILE=/path/to/ca-bundle.pem focus-editor`. `SSL_CERT_FILE` and `SSL_CERT_DIR` override the native certificate locations, so the selected bundle or directories must include all the roots you need, including the proxy CA. External tools such as Git, Codex, and OpenCode manage their own TLS settings.

Automatic releases build Linux and cross-compile macOS on Linux runners from the exact checked main commit. Each architecture publishes after its own checks/builds and shared tooling checks pass, without waiting for other architectures. Builds use committed versions without stamping files or pushing version commits during CI.

Each editor architecture publishes its own checksum file: `SHA256SUMS-linux-amd64`, `SHA256SUMS-linux-arm64`, `SHA256SUMS-macos-amd64`, or `SHA256SUMS-macos-arm64`. Download the matching archive and checksum file, then run `shasum -a 256 -c <checksum-file>`. Legacy `SHA256SUMS` and `SHA256SUMS-macos` are added once both architectures for that operating system are available. Current updaters and the release installer prefer architecture checksums and fall back to legacy files; older editors that support the archive format can update once their legacy checksum file exists. Builds are retained as workflow artifacts for seven days. Each macOS archive contains `Focus Editor.app`, installation notes, and legal files. The app bundle contains both the editor and server. macOS 11 or newer is required. The app is ad-hoc signed and is not notarized; see the included [macOS installation notes](scripts/release/INSTALL-macos.txt).

Finder launches retain the inherited PATH and add `~/.local/bin`, `~/.opencode/bin`, `/opt/homebrew/bin`, and `/usr/local/bin` for external tools. Git, Docker, Codex, and OpenCode are separate installations; authenticate assistants with their CLI first. Run `focus-editor --version` (or the app's executable path with `--version`) to check the version without opening a window.

In GitHub Actions, open **Release editor**, choose **Run workflow** from `main`, and select **patch** (the default), **minor**, or **major**. The workflow bumps above the highest stable editor version in the selected source, tags, or releases, including drafts. It checks and packages Linux amd64/arm64 and macOS Intel/Apple Silicon from one detached version commit. After all four builds pass, it tags that commit and publishes the draft once the four archives and all checksum files are present. The commit is available through its release tag and leaves `main` unchanged.

If a build or publication fails, use **Re-run failed jobs** on the original Actions run within the seven-day artifact retention period. This reuses the saved source and successful build artifacts. Publication verifies existing uploads before continuing and stops on a conflicting tag or asset. Approve the `release-version` jobs if the repository requires environment review.

To dispatch **Release editor** from the command line, use Python 3.11+ and an authenticated GitHub CLI (`gh auth login`) with Actions write access:

```sh
python3 scripts/release/release_editor.py
python3 scripts/release/release_editor.py --patch
python3 scripts/release/release_editor.py --version 0.8.0
python3 scripts/release/release_editor.py --with-addon
```

The helper dispatches the workflow on `main` and prints the run URL. It defaults to patch. Use `--minor`, `--major`, or `--version x.y.z` to choose another increment or an explicit version above the source and all stable editor tags and releases. `--repo owner/repo` selects another repository. `--with-addon` also dispatches one independent minor release per indexed source addon in that repository.

The **Tests and releases** workflow handles editor and addon releases. On a main push it compares package versions before and after the push. Only increased versions publish: editor Cargo.toml/Cargo.lock must agree; addons additionally require a matching addon.toml. Other TOML edits and existing planned index entries run checks without publishing. Tags are `v<x.y.z>` for the editor and `addon_<id>_<x.y.z>` for addons. Saving a draft or pushing a tag alone does not build downloads.

Each architecture verifies its package set, reserves the immutable version tag at the tested SHA, and uploads its assets without replacing existing files. The first successful architecture makes the release public; subsequent architectures add verified packages to the same release. The highest public editor version becomes latest when its first architecture publishes; addon releases never become latest. Retry failed architecture jobs on the original main run. Matching uploads are verified and reused; different inputs require a newer version. Publication uses GitHub's built-in token with `contents: write`; addon index writes use the release App described in [release permissions](.github/RELEASE_PERMISSIONS.md).

Branches with an open PR run the PR checks; their push run only routes the event. Branches without a PR run push checks. Both compare with their merge base against main; main compares the before/after commits of its push. Main also cancels still-running branch/PR checks whose commits it incorporates, including squash merges, while preserving unrelated and newer work. The workflow reports the selected jobs and check durations.

| Changed paths | Checks |
| --- | --- |
| `src/`, root Cargo files, editor tests/assets | Editor |
| `addons/<id>/` | That addon, including embedded resources |
| `crates/` | Editor, shared crates, and all addons |
| `scripts/ci/`, `scripts/release/`, `addons.json` | Python tooling and index validation |
| Shared build/workflow configuration | All projects and tooling |
| Documentation only | No Rust compilation |

Selected projects check and publish in four independent target groups: Linux amd64, Linux arm64, macOS Intel, and macOS Apple Silicon. All build jobs use Linux runners: `ubuntu-24.04` for x86-64 targets and `ubuntu-24.04-arm` for ARM64 targets. Publication depends on its target checks, applicable container smoke checks, and shared tooling checks. Workspace addons publish GNU and musl packages together within their Linux architecture group. `CI summary` remains an aggregate PR check and does not gate publication. Feature branches never publish release artifacts; main pushes without version increases stop after checking. A non-release main push can reuse passing checks from a same-repository PR when its base, tested tree, and pinned image match.

CI directly uses the public [`joseluisq/rust-linux-darwin-builder`](https://github.com/joseluisq/rust-linux-darwin-builder) **1.89** multi-architecture image, pinned by digest in `scripts/ci/image.py`. This Bookworm-based image preserves Ubuntu 24.04 runtime compatibility. Setup installs Rust **1.99.1**, rustfmt, Clippy, project system libraries, and Zig **0.15.2** for the editor. Target linkers and the macOS SDK come from the upstream image. No repository CI image is built or published, and an unavailable pinned image fails the build rather than changing the build environment. Component, target, toolchain, and profile Cargo caches remain separate.

Linux GNU and musl tests execute on matching CPU architectures. Darwin tests are **compile-only** (`cargo test --no-run`); Linux cannot execute them or validate macOS GUI behavior, Keychain integration, or Gatekeeper policy. OSXCross builds both macOS release architectures with a minimum deployment target of **11.0**. Packaging statically checks Mach-O architecture, linked libraries, and deployment metadata. A host-built SDK helper reads embedded addon manifests without executing foreign binaries. The pinned **rcodesign 0.29.0** tool ad-hoc signs app bundles and nested executables on Linux. Code hashes, resource seals, and extracted archive contents are checked; these checks do not replace Apple's native signature or runtime validation. Releases remain unnotarized.

Formatting, Clippy, test compilation, test execution, and optimized builds run with bounded deadlines. Failed or cancelled phases clean up their process trees; timeout process listings and Cargo timing reports are uploaded as `ci-diagnostics-*`. Platform jobs have a 90-minute limit; publication has a 15-minute limit. Docker integration smoke tests retain Linux host runners so bind mounts and isolated container lifecycle checks work normally.

Addon releases use committed metadata. The root [`addons.json`](addons.json) records every addon, its source directory, version history, editor/protocol compatibility, publication state, and verified per-platform download metadata. Archives remain on GitHub releases as `addon_<id>_<x.y.z>`. The installer reads the index once and displays only each addon's newest **published** version compatible with the current editor, protocol, and platform. Older compatible versions remain available; no release-history scan is needed. An incompatible installed addon remains visible for management and removal.

In **Actions → Release addon → Run workflow**, select `main`, an addon, and a patch, minor, or major increment. You can also supply an explicit version or editor compatibility bounds. The workflow saves a detached version commit, builds and checks every configured target, then publishes the tagged commit and registers its packages in `addons.json`. This includes both Linux musl targets for workspace addons. See [release permissions](.github/RELEASE_PERMISSIONS.md) for credential setup.

You can dispatch the same workflow with Python 3.11+ and an authenticated GitHub CLI (`gh auth login`) with Actions write access:

```sh
python3 scripts/release/release_addon.py
python3 scripts/release/release_addon.py --addon github --patch
python3 scripts/release/release_addon.py --addon github --version 0.6.0
python3 scripts/release/release_addon.py --addon github --minor
python3 scripts/release/release_addon.py --addon github --addon codex --patch
python3 scripts/release/release_addon.py --all --patch
python3 scripts/release/release_addon.py --addon lsp-rust --patch --to 0.6.0
python3 scripts/release/release_addon.py --all --patch --from 0.5.0 --to 0.6.0
```

The script dispatches one run per selected addon on `main` and prints each run URL. Repeat `--addon` to select several, use `--all` for every indexed source addon, or omit both to choose an addon interactively. Without a bump or version flag, the interactive menu defaults to patch. Noninteractive use requires explicit addon selection and a bump or version flag. `--repo owner/repo` selects a repository with the same workflow and index.

Each addon uses its source version, the latest index entries, and any existing tags or releases to determine the next version. `--from x.y.z` changes the inclusive lower editor bound and `--to x.y.z` changes the exclusive upper bound. Omitted bounds retain their source values. Rerun a failed workflow to reuse its saved commit and build artifacts while they are available.

For main-push releases, publication requires a version increase. Bump addon.toml, Cargo.toml, and the local package entry in Cargo.lock together. A manual TOML/lockfile bump works without editing addons.json because publication records its plan after its architecture checks pass. New plans receive a frozen `expected_targets` list. A release becomes published with its first verified architecture, and subsequent jobs may append missing target packages. Existing package checksums, release identity, compatibility, and target plans remain immutable; historical published records without that marker cannot be extended. Code, dependency, compatibility, and index-only changes do not publish unchanged versions. The installer immediately selects the newest compatible published package for its own target, retaining an older compatible version where the new architecture is unavailable. Each architecture includes its own catalog and `SHA256SUMS-<platform>`; combined `addons.json` and `SHA256SUMS` assets are added after all addon targets exist.

After each architecture publishes, its job uses the `release-version` environment and release GitHub App to append verified archive names, sizes, targets, and SHA-256 hashes to main's index. Updates use file-SHA conflict checks with bounded retries and jitter to preserve simultaneous architecture registrations. Index-only pushes do not schedule another release. Planned versions and historical reserved drafts are never offered for installation.

In repository Settings → Environments → `release-version`, allow the exact **Branch** `main`. Publication now runs from main for both editor and addons; a tag rule such as `*` does not allow branch runs. Otherwise, GitHub rejects the publish job before it starts. See [release permissions](.github/RELEASE_PERMISSIONS.md) for the App setup.

Retry failed architecture jobs in the original **Tests and releases** main run to reuse its tested commit and immutable tag. Already published architectures stay available when another architecture fails. If registration fails after upload, retry that architecture's publication job to verify existing assets and repair its index entry. To supersede failed build inputs, prepare a newer version; unrelated later pushes do not retry failed releases automatically.

The helper discovers indexed source addons; add an empty index entry to select a new addon through it. A newly added addon with consistent committed TOML/lockfile versions can publish its first version directly on main, and publication creates its index entry. CI validates index history and planned/source metadata. Check the index locally with:

```sh
python3 scripts/release/addon_index.py check
```

The included index imports historical published catalogs and reserves draft or incomplete releases without advertising them. For another repository, perform the one-time migration into a new file, review it, and commit it as the root index:

```sh
python3 scripts/release/import_addon_index.py --repo owner/repo --output imported-addons.json
```

The importer scans release history for migration. Routine addon preparation reads the committed index, and publishing uses exact-tag lookups.

### Remove releases

Use Python 3.11+ and an authenticated GitHub CLI with repository push access so draft releases are visible. `--apply` requires Contents write access, and removing indexed addon versions requires permission to update `addons.json` directly on `main`. On NewCode, use an authorized release App installation token via `GH_TOKEN` for that catalog update. See [release permissions](.github/RELEASE_PERMISSIONS.md).

Pass one or more versions. Each version applies to every selected target. Use `--editor` for `v<version>` tags, repeat `--addon NAME` for exact addon IDs, or use `--all-addons` to include source, catalog, and historical addons with releases or tags. Addons require stable `x.y.z` versions. `--repo owner/repo` selects another repository.

```sh
python3 scripts/release/remove_release.py 0.8.2 --editor
python3 scripts/release/remove_release.py 0.6.1 0.6.2 --addon github --addon codex
python3 scripts/release/remove_release.py 0.6.2 --editor --all-addons
python3 scripts/release/remove_release.py 0.6.2 --editor --all-addons --apply
```

The command previews by default. After checking the preview and letting publication jobs for the selected versions finish, rerun with `--apply`. The command removes the selected versions from the catalog on `main` first, then deletes each GitHub release followed by its tag. If the catalog update fails, release and tag deletion stops before it starts. Other failures are reported by tag and the command exits nonzero. After resolving the failure, rerun with `--apply`. If an explicitly selected retired addon was known only by a release or tag that has since been deleted, omit that addon from the retry.


## Build and run

Install Rust 1.95 or newer and the system libraries required by eframe/winit for your Linux distribution, or Xcode Command Line Tools on macOS. Git must be installed for Source Control. The Codex panel requires an installed, authenticated `codex` executable on your `PATH`. OpenCode requires an installed `opencode` executable with a configured provider; it is disabled by default.

The terminal uses a vendored `egui_tty` 0.2.0 widget and the Ghostty VT engine. Building requires **Zig 0.15.2** on `PATH`; the development container and release workflow install it automatically. The install script also installs `cargo-zigbuild` through Cargo if it is missing. To install Zig into a dedicated build directory:

```sh
python3 scripts/install-zig.py /tmp/focus-zig
export PATH="/tmp/focus-zig:$PATH"
cargo run --release
```

The first build downloads the pinned Ghostty source and Zig packages. Subsequent builds reuse Cargo's build directory. For a network-free build, prefetch the pinned source and Zig packages and supply `GHOSTTY_SOURCE_DIR` and `GHOSTTY_ZIG_SYSTEM_DIR` as described by `libghostty-vt-sys`. `cargo --offline` alone does not prevent its native build script from fetching missing sources. Release binaries link the VT engine statically; users do not need Zig or the Ghostty application installed.

By default, the editor opens a native desktop window without requiring Chromium. Use `--ui` to select it explicitly. With `--browser`, the editor opens a dedicated, resizable Chromium app window with no tabs or address bar. It uses a private temporary browser profile, with extensions and synchronization disabled, and keeps Chromium's renderer sandbox enabled. Your personal browser profile is separate. The editor interface renders in a WebGL 2 canvas connected to a private localhost server; files, Git, terminals, Dev Containers, and addons run in the Rust process with normal host access. Browser assets are embedded in the executable, with no Node.js, Electron, web build step, or external asset downloads. Local file/folder selection uses desktop dialogs; remote controllers use an in-editor host filesystem picker.

The [experimental WebAssembly build](experiments/wasm/README.md) runs a sample editor in the browser. Its guide covers downloading the CI artifact, serving it locally, and comparing it with native and regular browser mode.

On Linux, the launcher searches `PATH` for `chromium`, `chromium-browser`, `google-chrome`, and `google-chrome-stable`. On macOS it also checks Chrome and Chromium app bundles in `/Applications` and `~/Applications`. If no compatible browser is installed, install one or use `--ui`. Browser startup or sandbox failures are reported in diagnostics; the launcher never retries without the sandbox. External links open in your normal system browser.

Choose either presentation:

```sh
focus-editor ~/projects/my-app
focus-editor --browser ~/projects/my-app
# From source, use the native desktop window:
cargo run --release -- ~/projects/my-app
# List available options without starting the editor or server:
focus-editor --help
focus-editor-server --help
```

On Linux and macOS, both modes open in the background and immediately release the terminal. Use `--foreground` to keep the editor attached for debugging. Each launch opens a separate instance. App windows and native windows use **Focus Editor — workspace-name** as their title. Relative workspace paths are resolved for display: launching with `.` shows the actual folder name in the title and toolbar, with the full resolved path in the toolbar tooltip.

Each app window uses a private loopback connection. Refreshing or reconnecting preserves unsaved buffers, running terminals, and addon state in the same backend process. The session stays alive while its app window is running, including during temporary connection loss. Closing the window warns about unsaved documents, then saves workspace settings, stops owned PTY and addon processes, and removes the temporary browser profile. Waiting at that warning keeps the session alive until you respond. Unsaved buffers are not written to disk automatically. Separate launches use independent browser profiles and editor instances.

Clipboard actions may require browser clipboard permission. The browser uses the shortcuts for the computer running the browser. Chrome also binds Command+S and Command+F on macOS and Ctrl+S and Ctrl+F on Linux. If the browser handles either shortcut, use **Save** or **Edit → Find in File**. If it handles Command+W or Ctrl+W, use the close button on the editor tab. The app window displays an instruction to use desktop mode if WebGL 2 is unavailable.

### Shared remote server

Start the separate server when you want browser access:

```sh
focus-editor-server --init
focus-editor-server
focus-editor-server --bind 0.0.0.0 --port 8999
focus-editor-server --config /path/to/server.toml
# From source:
cargo run --release --bin focus-editor-server
```

Use `--init --config /path/to/server.toml` to configure a custom file. Setup prompts for the bind address, port, username, and password. It hides password entry and confirmation, saves an Argon2id verifier, and exits. Run it again to edit the file. Press Enter to keep a displayed default or keep using the current password if a valid verifier is saved. Use `--help` to list server options.

The server stays in the foreground and defaults to **0.0.0.0:8999**. It requires no display or Chromium installation. On Linux, the default file is `$XDG_CONFIG_HOME/focus-editor/server.toml`, normally `~/.config/focus-editor/server.toml`. On macOS it is `~/Library/Application Support/focus-editor/server.toml`.

To configure HTTP Basic Auth by hand, run `focus-editor-server --hash-password` in a terminal, enter and confirm your password, and copy the full output into `password_hash`. When upgrading, remove the old `password` field before restarting. You can also run `--init` to update an existing file interactively. Use the original password when signing in through the browser.

```toml
bind = "0.0.0.0"
port = 8999
username = "nicolas"
password_hash = "<full output from focus-editor-server --hash-password>"
```

Keep the file readable only by your user (`chmod 600 /path/to/server.toml`). CLI bind/port values override the file. `FOCUS_EDITOR_SERVER_USERNAME` and `FOCUS_EDITOR_SERVER_PASSWORD` override file credentials. Missing credentials or invalid configuration stop startup; there is no default password. Diagnostics go to `focus-editor/logs/server.log` under the application data root. `--log-level` and `--version` are available on both executables. The old `focus-editor --server` command now reports the separate binary to run.

Open `http://HOST-IP:8999` and log in once. The sidebar lists running editors and known workspaces for the same OS user and application data directory. Regular app-window and `--ui` launches register automatically. They work independently when the server is absent and announce themselves again when it returns.

The **Workspaces** list remembers folders opened locally, including previously saved workspaces. **Add workspace** accepts an absolute folder path on the editor host. Click **Start** to launch a stopped workspace without opening a local window; its live editor appears in the same page. Running workspaces offer **Open** links instead. Simultaneous Start requests share one launch. Missing folders remain listed as unavailable. Install `focus-editor` beside `focus-editor-server` or put it on the server's `PATH` so new sessions can be launched. Headless startup diagnostics are stored in `focus-editor/logs/headless-<workspace-id>.log`.

Select an editor and click **Take control** to send input. Multiple viewers share its actual unsaved buffers, cursor, terminal, Git, and addon state, with one controller at a time. The local window can take control back. Remote workspace/file selection browses files on the editor host. Browser clipboard permissions and shortcuts depend on the browser; keyboard copy/paste also works over ordinary HTTP.

Closing a browser or stopping/restarting the server leaves **all editor sessions running**, including sessions started from the page. Restart the server to reattach to the same processes and unsaved state. Use **Stop** to end a browser-only session; dirty documents offer **Save and stop**, **Discard and stop**, or **Cancel**. Failed saves keep the editor running. Local app/native sessions close through their own windows. Saved workspace history remains available afterward; stopping a session does not preserve discarded unsaved buffers.

The server uses private per-user discovery, authenticated loopback registration, and private editor bridges. Individual editors do not bind public ports. Only one server runs for each user/data directory. TLS and external network routing can be provided separately. Restart binaries from versions predating instance registration once after upgrading. Release archives contain both executables; `cargo run` still defaults to the desktop editor.

Keep the editor attached to the terminal for debugging:

```sh
cargo run --release -- --foreground
# Or, for an installed executable:
focus-editor --foreground
# The same debugging option works with the browser window:
focus-editor --browser --foreground
```

App-window mode prints its complete session URL in the foreground for diagnostics, including a private `#` fragment needed to connect. Treat the complete URL as a session credential; it is excluded from application diagnostic logs. If Chromium cannot start, inspect the foreground error or use `--ui`.

Each launch starts a fresh diagnostic file at `$XDG_DATA_HOME/focus-editor/logs/launch.log`, usually `~/.local/share/focus-editor/logs/launch.log` on Linux or `~/Library/Application Support/focus-editor/logs/launch.log` on macOS. Failures to create the log or spawn the editor are reported in the launching terminal. Errors after detachment are recorded in the log.

Open a workspace directly:

```sh
cargo run --release -- ~/projects/my-app
```

## Addons

Addons compile independently from the editor and run as separate executables. The main Rust process renders their native panels. Open **Addons**, the activity-bar entry immediately below Source Control, or use **Addons → Manage addons…**. **Installed** lists local addons and their status; **Available** lists the official release packages. Search either list and select an addon to see its details in the center. Enable/disable, restart, credentials, and uninstall controls are in those details.

Choose **Refresh / check updates** to fetch the central addon index from `franchet-ovh/NewCode`. The default `latest` displays only the highest published stable version of each addon compatible with the current editor, protocol, and platform. Historical compatible releases remain in the index. You can enter an explicit addon release tag, or an older editor release tag with a legacy catalog. Index and catalog requests are anonymous and do not use stored addon credentials.

Each addon declares `editor_version_req` using Cargo/Rust SemVer requirement syntax, initially `>=0.4.8, <0.5.0` for the included addons. Installation, upgrades, and loading check that range, the addon protocol, and the platform. This allows editor patch updates to reuse an addon without republishing it. Legacy schema-1 catalogs retain exact editor-version matching; older installed manifests without a range retain protocol/platform validation. Install an updated editor before using schema-2 catalogs.

Addon binaries expose their build metadata as JSON with `--info`. Addon archives that require Focus Editor 0.7.6 or newer can ship that metadata in the executable and omit `addon.toml`. Addon Management reads the embedded metadata without launching the addon, including for container packages built for a different platform. Packages that support older editors retain the TOML file.

Installed addon releases live under `<root>/addons/<id>/v<version>/`. The executable keeps its usual path under `<root>/addons/<id>/` through a symlink. An upgrade switches the active release and restarts the addon. Previous releases are retained until the addon is uninstalled.

Installation and updates are manual. **Install local addon…** accepts a trusted `addon.toml` or standalone addon `.tar.gz`. Downloads, checksum checks, extraction, and replacement run in the background. Failed replacements restore the previous installation; an interrupted replacement is recovered on discovery. Updating restarts only the affected addon, and another editor instance using it prevents replacement. **Rescan installed** finds packages installed outside the editor. Installation does not load code from the open repository.

Installed addons live beside the logs directory:

```text
~/.local/share/focus-editor/
├── logs/
├── addons/github/       # executables and assets
├── container-addons/    # shared portable addon packages
├── editor-settings.toml # global editor defaults and file-type preferences
├── workspaces/<id>/
│   ├── settings.toml    # workspace settings, tabs, and addon activation
│   ├── addon-data/      # workspace-specific non-secret addon state
│   └── dev-container/   # managed-container histories, credentials, tooling, and launches
└── addon-receipts/      # installed source/release metadata
```

Linux respects `XDG_DATA_HOME`; macOS uses `~/Library/Application Support/focus-editor/`. Updates keep data and OS-keyring credentials. Uninstall preserves workspace state and OS-keyring credentials. Use **Credentials → Forget** before uninstalling to delete a stored token.

The editor loads installed addons only from this shared application data root. Build and install GitHub from source separately:

```sh
cargo build --release --bins
python3 scripts/addons.py --release --install --addon github
cargo run --release -- .
```

Omit `--addon` to build/install every discovered addon; repeat it to select several. Local source installation uses the built editor (or `focus-editor` on PATH) for compatibility validation. Run `python3 scripts/addons.py --test` to format-check and test the SDK and addon crates. For an isolated Linux development installation, use `--data-root "$PWD/target/dev-data/focus-editor"` and launch the editor with `XDG_DATA_HOME="$PWD/target/dev-data"`. A plain `cargo build` builds the editor and SDK, without compiling addon executables. See the [addon SDK contract](crates/addon-sdk/README.md) for manifests, packaging, and development.

Codex and OpenCode are optional, independently compiled addons. They occupy the existing right-hand dock. Install either one or both, and use the **Enabled** control in the Addons manager to choose which run. When both are enabled, status-bearing tabs select the visible panel while both continue processing events. Disabling every right-dock addon gives the width back to the editor. A fresh installation enables Codex by default and leaves OpenCode disabled.

To install only selected addons:

```sh
python3 scripts/addons.py --release --addon codex --install
python3 scripts/addons.py --release --addon opencode --install
```

All addon installations share the directory beside logs. Omitted addons are not required by the editor. The SDK's `panel = "right"` capability is available to any addon; simple panels use native declarative widgets, and richer panels can use the optional shared surface runner. See [the UI addon helper](crates/addon-support/README.md).

The GitLab addon provides the same issue and review workflow using GitLab issues and
merge requests. Open **Manage connection** in GitLab and save an access token with
`api` and `write_repository` scopes. GitLab.com is the default. For a self-managed
instance, launch the editor with `FOCUS_GITLAB_ORIGIN=https://gitlab.example.com`
using the instance's HTTPS origin and port, if needed. The addon matches the configured
origin to the workspace's Git remotes, including nested groups, and uses an origin-specific
OS keyring entry. HTTPS Git operations use the saved token. SSH remotes use the host's Git
and SSH configuration.

With Agents enabled, GitLab uses the same `ai:ready`, `ai:validated`, and
`ai:automerge` labels and shares the workspace's worker limit and harness setting.
GitLab's approval and pipeline rules govern merge requests, including merge trains
when the project enables them.

**Local Issues** stores its issue list in `.focus-editor/issues.json` in the
current workspace. Enable Local Issues and select it as **Issue manager** in
**Addons → Agents**. Create an issue with `ai:ready` to queue a read-only
plan. Open the saved plan in Local Issues and add `ai:validated` to queue
implementation with the selected model and thinking labels.

Set **PR/MR manager** to **GitHub** or **GitLab** to publish to the repository
selected in that addon. The local issue records the review URL. **Automatic**
uses the source forge for GitHub and GitLab issues. For Local Issues,
**Automatic** and **None** retain the changes in the job worktree, which
you can open from Agents. Changing these settings affects new jobs.

The GitHub icon opens **Issues** and **Pull requests** for the active workspace's GitHub.com remotes, preferring `origin`. Select a repository, filter loaded items, load more results, or open Markdown details. The panel provides:

- **Create issue branch & checkout** (`gcmr`): links an `issue-N` branch to its issue, with editable base/name and explicit existing-branch reuse.
- **Create branch, checkout & start AI**: choose an installed Codex or OpenCode addon, its model, mode, and reasoning option. The choices come from the connected addon's live capabilities; Plan mode and High reasoning are preferred when available. After a successful branch checkout, the selected assistant opens a fresh session with the issue title, description, repository, and URL, and its right-hand tab is selected. Existing sessions and unsent drafts are preserved. Enable/connect the assistant first; failed or cancelled checkouts never send the issue to AI.
- **Push & create PR** (`gpc`): previews editable title/body and the destination before pushing; associates known issue branches with `Closes #N` and recognizes existing PRs.
- **Auto-merge (squash)** (`gpma`): respects checks/protections and merge queues. **Delete branches after merge** is unchecked by default. Selected cleanup waits for a confirmed merge, preserves new commits and occupied worktrees, and resumes when the addon runs again. GitHub's own repository deletion setting still applies.

#### Automatic issue agents

[Agents workflow and troubleshooting guide](docs/agents-workflow.md)

Install **Agents** from Addons (category **IA Tools**), then select its **IA Harness** in the installation details. The choice is saved per workspace and can be changed in **Addons → Agents**. If no compatible harness is installed, setup offers catalog or local installation and returns here afterwards. Enable and authenticate the selected Codex or OpenCode harness, then open GitHub. Add **`ai:ready`** to an open issue in the selected repository. Agents requests eligible issues from GitHub every five minutes, even when its panel is hidden, and starts queued jobs as worker slots open. The selected harness first runs in **Plan mode**, with read-only access to the existing checkout and no new branch or worktree. It posts an implementation plan and recommends an available model and thinking effort through **`ai:model:<model ID>`** and **`ai:level:<effort ID>`** labels (`ai:level:default` uses the backend default). The planner receives the live harness catalog and is instructed to choose the least costly sufficient model and effort while preserving quality.

Review the plan, adjust the model/thinking labels if needed, and add **`ai:validated`** to start implementation. Exactly one supported model label and one supported level label are required. Validated work has priority, oldest first within each stage. Planning and implementation share the configured worker limit across editor instances, with one worker by default. **Pause issue queue** stops new dispatches; running jobs are unchanged. Other repositories are discovered when opened in the addon.

Implementation creates an isolated worktree on a linked `ai/issue-<number>` branch through **Create branch, checkout & start AI**. Your current checkout and unsaved buffers are unchanged. The issue's details also offer **Run unattended in an isolated worktree (Agents)** for manual dispatch; select an implementation mode rather than Plan. Ordinary unchecked handoffs still use the current workspace and selected assistant. Codex and OpenCode jobs run in separate sessions on the selected addon's server and use its authentication and configuration. When the workspace is attached to a Dev Container, jobs use that container's server and toolchain. New implementation worktrees are created under the runtime user's `$HOME/.local/share/focus-editor/agents/worktrees`. The container needs a writable mount of the host repository's Git metadata and Python 3 for worktree validation. Use **Open worktree** to open an integrated terminal in the container checkout.

The independently installed **Agents** addon lists the current workspace’s jobs, including their stage, branch, status, session ID, result, validation, and PR link. It provides **Copy path**, **Open worktree**, **Stop**, and **Retry / resume** actions. Running jobs stay with their originating workspace when you switch. Job records live in the workspace’s `settings.toml` under the central application data root. New host worktrees and materialized skills live under that workspace’s `agents/` directory. Legacy records migrate when their worker locks are free, and registered legacy worktrees keep their paths. Retries keep the job’s original harness and use its current settings and Dev Container attachment.

Use **Delete issue…** on an idle job to remove both local phases for that issue, their saved harness sessions, and any clean worktree and saved workspace entry. Enable **Show finished jobs** to find published or merged jobs. Close editors using the worktree and move or commit local files before deleting. If cleanup is interrupted, use **Retry deletion…**. The GitHub issue, labels, pull request, and branches are kept. The queue can pick up an eligible issue again. Older harness versions may need an update to delete saved sessions.

The bundled skills guide planning or implementation and validation. Implementation processes use scoped writable roots, build caches, network access, and `approval_policy=never`; no global Codex settings are modified. Managed permission restrictions still apply. Permission failures or missing product decisions produce a blocked/needs-input result, visible in Agents. Explicit retries retain the recorded session and worktree; planning retries perform a fresh read-only analysis. Disabling, restarting, or uninstalling Agents, or editor shutdown, stops its background sessions or workers; each run has a one-hour timeout. Agents checks operational failures at the next queue refresh. A quota-blocked job resumes automatically when its recorded harness confirms available quota. Interrupted jobs require explicit retry after restart.

After a ready implementation result, the GitHub addon commits and pushes the issue branch and creates a **non-draft pull request**, with validation details and `Closes #<number>`. Publication uses the existing GitHub connection; coding workers do not receive the addon's stored GitHub token. The issue must still be open, and queued implementations must retain `ai:validated` before publication. Duplicate runs and publication retries reconcile retained records and existing PRs. Failed publication can be retried without running the coding session again. If files changed after validation, publication stops; use **Re-run coding and checks** before retrying.

Open issues labeled **`ai:validated`** can trigger conflict repair on an existing PR. The queue checks the tracked PR first. For an untracked issue, it checks the conventional branch and GitHub-linked PRs, and adopts a conflicting PR only when there is a single open candidate with a head in the same repository. Ambiguous matches and fork heads require manual handling. Unknown mergeability is checked again on a later poll.

Add **`ai:fix_tests`** to an open, validated GitHub issue with a tracked PR to repair failed checks. Agents polls the current PR head and waits for all checks to finish before assigning a repair worker. Other queued jobs can run while checks are pending. With only `ai:fix_tests`, the maintainer merges the PR.

Add **`ai:auto-merge`** or **`ai:automerge`** to opt into automatic squash merge and behind-branch repair. Agents also adds `ai:fix_tests` to the issue. To stop both automatic merge and check repair, remove the auto-merge label and `ai:fix_tests`. Cancel any already submitted merge request on GitHub. GitHub protections and merge queues govern merging.

Repairs share the configured worker limit and use either the saved model and thinking settings or the validated labels for an adopted PR. The host prepares the repair in an isolated worktree and publishes verified changes by fast-forward to the existing PR only if its identity, head and base still match. Three automatic repair attempts are allowed. A stale head or a permission or tool error can stop the job and retain the worktree for recovery. More than 100 check contexts require manual inspection. Once a PR is confirmed merged with successful checks, the addon removes its clean worktree only if its head and validated files still match. Changed worktrees are retained for inspection. Branches and job records are retained; releases are never published by this workflow.

GitHub uses installed `gh` and its existing login. If `gh` is absent it uses GitHub's HTTPS REST/GraphQL APIs. New personal access tokens are entered through the native credential dialog and stored only in Linux Secret Service or macOS Keychain. A locked/unavailable keyring produces an error instead of a plaintext credential file. Credentials stay on the host, including when Git commands run in a Dev Container. Existing SSH agents and Git credential helpers remain supported. Anonymous API reads can work for public repositories; private reads and writes require appropriate access.

Git mutations share Source Control's operation lock. Checkout prompts to save unsaved editor buffers and refuses worktree conflicts. Addon diagnostic messages appear under **Logs → Addons**, with protocol payloads and credentials excluded.

PR creation uses the selected repository's configured remote. If that remote has a different push repository, configure/select a remote with matching fetch and push destinations before using this workflow.

## Dev Containers

To attach to an already running container, supply its name and the folder to open inside it:

```sh
focus-editor --attach-container my-container --container-workspace /workspaces/my-project
```

No `.devcontainer`, Compose file, host-path setting, or user setting is required. Focus Editor discovers the host directory from Docker's bind-mount metadata and uses the container's default user for terminals, Git, assistants, and language servers. Explorer, search, editing, and saved files use the corresponding host directory. The folder must be inside a bind mount whose source is accessible on the editor's machine; Docker-managed volumes and container-only folders are unsupported. The container must already be running and unpaused. The two flags also work with `--ui`, `--browser`, and `--headless`; do not supply a positional host workspace with them.

Attachment takes precedence over any project Dev Container configuration. It adds no mounts and does not change `.gitignore` or provision assistant history storage. Codex and OpenCode CLIs must be available and authenticated inside the container. The editor automatically stages their matching addon executables in the container user’s private application data directory. Assistant histories remain in the container's existing storage, whose persistence is controlled by its owner.

You can also select **Dev Container → Attach to container…** in an already running editor. Choose from the running Docker containers or enter a name/ID, then enter the absolute container workspace path. **Save all and attach** validates the workspace and saves all modified files before switching. Save failures leave the current session open. The editor keeps its process, window, and browser connections while restarting its terminal and services under the container runtime; it does not start, stop, or rebuild the container.

Container sessions have their own saved file tabs, separate from local workspace tabs. The first attachment starts with no files open; subsequent attachments to the same container ID and workspace restore its previous tabs, skipping missing files. CLI attachment uses the same history. A recreated container with a new ID starts fresh. **Dev Container → Detach** saves modified files and container tabs, then restores the local tab session for the mapped workspace. While attached, the menu offers only **Show logs** and **Detach**. **Show logs** opens the Dev Container log viewer. If saving fails, Detach keeps the attached session and unsaved edits open. Detaching leaves the container running. Ordinary workspace preferences remain shared. Switching workspaces clears the attachment, and closing the editor leaves the container running. Encoded VS Code `--folder-uri` arguments are not supported.

Focus Editor can also use a Docker Compose development container without Node.js or the Dev Container CLI. With a workspace open, use **Dev Container** in the toolbar to start the service defined by `.devcontainer/devcontainer.json`. The container stays running when the editor closes; use **Stop** from the same menu when needed. **Rebuild** and **Rebuild without cache** are available before connecting, while connected, and after a failed build or start. Both recreate the container; the latter rebuilds the service and its buildable dependencies without using cached build layers. Neither removes volumes or saved assistant data. Each start or rebuild reloads `devcontainer.json`, so configuration fixes take effect on the next attempt.

The built-in backend supports Compose-based configurations with `dockerComposeFile`, `service`, `workspaceFolder`, and optional `remoteUser`. It starts the service with Docker Compose, then runs the integrated shell, Source Control commands, Codex, and OpenCode with `docker exec` in that container. Explorer, search, editing, and saved files stay on the host bind mount.

The launcher resolves build settings relative to the first Compose file's directory, matching Compose's normal build-context rules. For example, `.devcontainer/docker-compose.yml` with `context: .` and `dockerfile: ./vscode/Dockerfile` builds from `.devcontainer`, so `COPY ./vscode/files/toto.txt` reads `.devcontainer/vscode/files/toto.txt`. Start and Rebuild supply these resolved build settings through an in-memory override for every buildable service. Relative bind-mount sources resolve from the host workspace containing `.devcontainer`: `./repo:/repo` mounts `<workspace>/repo`, and `./settings.json:/etc/settings.json` mounts `<workspace>/settings.json`. This applies to dependency services as well as the selected service. Absolute bind paths, named volumes, and mount options are preserved. No configuration, Dockerfile, or source file is rewritten, and Docker reports missing build files instead of the launcher guessing a replacement.

Focus Editor mounts `<application-data>/workspaces/<id>/dev-container/` to persist Codex and OpenCode data across container restarts and rebuilds. This directory also holds workspace addon storage, Python tooling, and temporary addon launches. New storage does not modify the project or its `.gitignore`. Existing `.devcontainer/mounted_files/` data is imported before replacing its container mount; original files and existing `.gitignore` entries are retained. Migration stops on conflicting files or unsupported links instead of overwriting data. Older container-only histories are still imported on first startup. Deleting the new directory removes the saved container assistant data. Connected window and browser titles include **Devcontainer**.

Docker Engine is required; the Docker Compose plugin is additionally required for Compose-managed containers. Node.js and `@devcontainers/cli` are not required or installed. The bundled image installs Codex and OpenCode using their official curl installers as `vscode`, with both commands available to noninteractive `docker exec`. Custom images must provide the tools you enable. Dev Container Features and lifecycle commands are not interpreted by Focus Editor; express required setup in the Dockerfile or Compose service instead.

Temporarily disable an addon for one launch:

```sh
cargo run --release -- --no-addon codex ~/projects/my-app
```

The first build downloads crates from crates.io. Launching without a folder opens an empty explorer and editor. Click **Workspace** to select a folder and restore its saved tabs and settings. Each workspace has its own `workspaces/<id>/settings.toml` under the application data root, beside logs and installed addons. The ID is a hash of the canonical folder path, so symlink aliases share a workspace. Addon installation is shared; enablement, dock settings, and addon data are workspace-specific. Switching workspaces prompts to save or discard unsaved edits, or cancel. Editor indentation preferences also have a global `editor-settings.toml`; session state remains workspace-specific. Old global session settings and shared addon data are ignored.

### Tabs and indentation

Open **Edit → Indentation Settings…**, or click the indentation status widget, to
edit **Global** or **Workspace** preferences. Choose **All file types** for defaults
or a file type for specific overrides. Each value can inherit independently;
uncheck its override or choose **Reset to inherited** to remove it. Changes apply
immediately and persist. With no workspace, global preferences still apply.

Values resolve in this order, with later values winning: built-in defaults,
global defaults, global file-type overrides, matching `.editorconfig` properties,
workspace defaults, workspace file-type overrides. Workspace overrides therefore
take priority over `.editorconfig`. EditorConfig rules are refreshed on file
activation and checked once per second while an editor is visible.

- `tab_size` sets the distance between visual tab stops. At column 6 with a tab
  size of 4, a literal tab advances two columns to column 8 (columns here start at zero).
- `indent_size` sets the columns added or removed by block indentation.
- `insert_spaces` controls whether Tab inserts spaces or a literal tab character.
- `auto_indent` preserves indentation on Enter and adds a level after Python block
  colons and opening delimiters in Rust, JavaScript/TypeScript, JSON, and CSS.
- `smart_backspace` deletes leading indentation back to the previous indent stop.
- `smart_tabs` uses tabs for nesting and spaces for alignment when tab mode is enabled.

Both widths default to 4; spaces, auto-indent, and smart Backspace are enabled.
Smart tabs are disabled. Makefiles default to literal tabs. Existing indentation
is reported in the status details but does not override configured values.
Supported widths are 1–256 columns.

For example, global `editor-settings.toml` can contain:

```toml
[defaults]
tab_size = 4
indent_size = 4
insert_spaces = true

[file_types.python]
tab_size = 6
indent_size = 6

[file_types.makefile]
insert_spaces = false
```

The equivalent workspace sections are `[editor.defaults]` and
`[editor.file_types.python]` inside its existing `settings.toml`. File-type keys
are `rust`, `python`, `javascript`, `typescript`, `json`, `toml`, `html`, `css`,
`sh`, `sql`, `md`, `yaml`, `makefile`, and `plain`.

Tab indents selected lines; Shift+Tab unindents them. With no selection, Tab moves
to the next configured tab stop. Each indentation command is one undo step.
**Convert Indentation to Spaces / Tabs**, available in the Edit menu and
indentation dialog, converts leading whitespace while preserving visual depth.
Inline tabs and line endings are preserved. Opening, saving, pasting, and changing
settings do not normalize the buffer. Formatting requests use effective tab size
and insertion mode; language servers may also apply their own formatting rules.

The bundled Rust Dev Container image updates the stable Rust toolchain during its build, installs matching `llvm-tools-preview`, and installs `grcov` with its published lockfile. Use **Dev Container → Rebuild** after changing the Dockerfile. The image also runs the official installers at `https://chatgpt.com/codex/install.sh` and `https://opencode.ai/install`; rebuilding selects their current default releases.

## Logging

Codex and OpenCode addons run inside the connected container and communicate with Focus Editor over Docker stdin/stdout. Their panel still appears in the host editor. OpenCode's HTTP server binds to container-local `127.0.0.1`; no published ports or host access to the container IP are required. Local workspaces run the same addons on the host.

The editor detects the container OS and architecture and obtains the exact release selected by the workspace as a static Linux x86-64 or ARM64 package. These portable packages support both glibc-based distributions and Alpine. Other platforms produce an explicit error. Preparation happens in the background, with progress in the addon status. Verified packages are reused from the host's `container-addons/` cache and staged into the container user’s application data directory, normally `${XDG_DATA_HOME:-$HOME/.local/share}/focus-editor/addons/`. Managed containers keep these shared executable copies under `$HOME/.local/share/focus-editor/addons/`, independently of the workspace-specific assistant `XDG_DATA_HOME`. Containers need a shell and standard tools including `getent`, `cut`, `sha256sum`, and `mktemp`; no Docker client is needed inside them.

Both assistants use the container user's existing CLI configuration, credentials, and environment, including container-local `CODEX_HOME`, `XDG_DATA_HOME`, and provider variables. Focus Editor does not copy host login files or provider variables into these launches. Authenticate the CLI inside the container before enabling its addon. Host-workspace launches retain their normal inherited environment.

The host saves the selected session, draft, and composer choices in workspace-specific addon snapshots, separately for host execution and each container workspace mapping. Container replacement retains these snapshots; backend conversation history stays in its existing container storage. Legacy `sessions.json` selections are imported without deleting the old files. Restart, disable, detach, and editor shutdown retire the owned addon and backend processes without stopping the container.

For offline use or local development, build a matching portable addon package with the musl target and import its `.tar.gz` through **Install local addon…**. The package is cached for container launches without replacing the host installation. Its addon ID, version, and local build timestamp (when present) must match the workspace release. Changing an existing workspace binary setting still takes effect after restarting that addon.

When installing from source on macOS or Linux, use `--container-target` to build and cache matching Codex and OpenCode packages as part of the install. This requires Zig on `PATH`, `cargo-zigbuild`, and the Rust target for the **container's** architecture. The cached packages work without a published addon release.

```sh
cargo install --locked cargo-zigbuild

# ARM64 Linux containers
rustup target add aarch64-unknown-linux-musl
bash scripts/install.sh --container-target aarch64-unknown-linux-musl

# x86-64 Linux containers
rustup target add x86_64-unknown-linux-musl
bash scripts/install.sh --container-target x86_64-unknown-linux-musl
```

Repeat `--container-target` in one invocation to install packages for both architectures. This option is available only for source installs.

Dev Container failure details are written to the application log at **Warn** level. Its toolbar menu shows a short failure message and offers **Retry**, **Rebuild**, and **Rebuild without cache**; opening the menu does not repeat diagnostics. Configuration, start/rebuild/reconnect, and stop errors include operation context. Failure records include the Compose exit status and captured stdout/stderr, with long output bounded while retaining its tail. Each diagnostic line gets its own timestamped record. Sensitive values and build-command payloads are redacted while surrounding failure explanations and exit codes remain visible.

The bottom panel has **Terminal** and **Logs** tabs. Switching to Logs leaves the terminal running and processing output, while keyboard input belongs to the log controls. Select **All**, **Editor**, **Git**, **Dev Container**, **Docker Compose**, **Terminal**, or **Addons** to view a component. Use search and severity filters, select/copy text, **Copy visible logs**, **Clear**, and **Follow latest**. Scrolling upward pauses following. **Dev Container → Show logs** opens the viewer with that source selected.

On phones and windows narrower than 900 logical pixels, **Panels** opens a scrollable navigation drawer. Choose Editor, Explorer, Search, Source Control, Terminal, Logs, Addon Manager, or an enabled addon to give it the full content area. Opening a file switches to Editor; diffs and addon details have Back controls. Switching panels preserves unsaved documents, running terminals, and addon drafts. **More** contains workspace and editing actions. In a touch browser, tap **Keyboard** to show or hide the software keyboard; navigation and scrolling do not open it automatically. Wider windows retain the desktop split layout and saved pane sizes.

Logs are current-session only: every editor launch starts an empty viewer and replaces `launch.log`; no previous records are loaded and no rotated history is kept. Each running editor's viewer is independent. The file path represents the newest launch; older running instances keep their own output handle. The viewer retains up to 10,000 records or 8 MiB and discards oldest records when full. **Clear** removes records for the selected source (or all sources) from the viewer; it leaves the current-session diagnostic file intact. Viewer filters do not change which levels are captured.

Docker Compose build/start/stop output streams live into its section, including successful progress. Codex and OpenCode process diagnostics appear in their sections; terminal input/output and OpenCode protocol payloads are excluded. At Debug or Trace level, the Addons section also includes incoming and outgoing app-server JSON, including message content, request IDs, methods, and numbered payload chunks. Credentials are redacted before either log sink.

Logging defaults to **Info**. Change it easily for a launch:

```sh
focus-editor --log-level debug .
focus-editor --foreground --log-level=trace .
cargo run --release -- --log-level debug .
```

Supported levels are `trace`, `debug`, `info`, `warn`, `error`, and `off`. Both flag forms work before or after the workspace argument, and background launching forwards the chosen level. Invalid levels fail before the GUI launches.

Settings → Logging saves an editor level for the next launch; restart the editor to apply it. The setting is stored in `$XDG_DATA_HOME/focus-editor/logging.toml` rather than in a workspace. An explicit `--log-level` or non-empty `RUST_LOG` takes precedence during that launch. Each add-on’s details also offer a Logging level: **Use editor level**, or an explicit level for that add-on. Saving does not alter the running process; use Restart on the add-on to apply its level.

- **Debug:** discrete editor/file/search/Git actions, terminal lifecycle and resizing, assistant controls, session and request activity. Codex app-server requests, responses, notifications, and approval/user-input replies include their redacted JSON payloads. Long payloads use numbered chunks rather than silently losing their bodies. Rendering frames, editor text contents, terminal input/output, credentials, and OpenCode protocol payloads are excluded.
- **Info:** important application, workspace, assistant, Dev Container, and session lifecycle events; successful commits, deletion, and path changes.
- **Warn:** recoverable operation failures, configuration fallbacks, and connection recovery. **Error** records fatal application failure. **Trace** adds low-level event metadata.

Records contain a timestamp, level, process ID, and component. Foreground launches write to both the terminal's stderr and the current-session file; background launches write to `$XDG_DATA_HOME/focus-editor/logs/launch.log`, normally `~/.local/share/focus-editor/logs/launch.log`.

For component filters, use `RUST_LOG`, for example `RUST_LOG=warn,focus_editor::git_ui=debug focus-editor .`. An explicit `--log-level` takes precedence over `RUST_LOG`. With neither set, application Info and dependency Warn are enabled. Only the current launch is retained; the next launch replaces the file without creating history or rotated backups.

## Filesystem refresh and external edits

Explorer caches directory listings. **Reload Explorer** refreshes the listings and Git status. Collapsing and expanding a folder also reloads its listing. Editor file operations and newly discovered Git change paths refresh the listings automatically.

Open files are checked through metadata about once per second, with a new 800–1,200 ms interval each cycle. When a local file changes on disk, **Overwrite** saves the editor contents over the disk version, **Reload** discards unsaved edits and reads the disk version, and **Cancel** keeps editing unchanged. Saving after Cancel asks again if the disk version still differs. Merge conflicting edits manually.

Explorer shows a Git status letter on changed file rows, such as **M** for modified and **N** for untracked. Hover over the row for the status description. Explorer discovers changes when opened and every three seconds while visible. Source Control also discovers changes on open, through **Refresh repository status**, and after editor saves and file operations. The lightweight background checks cover known changed paths and repository metadata.

## Layout and appearance

Open **Settings → Layout** to switch between **Normal** and **Panels** while the editor is running. The choice is saved per workspace. With no workspace open, the choice lasts for the session. Normal uses the compact drawer on narrow screens.

Use `focus-editor --panels [WORKSPACE]` or `focus-editor --browser --panels [WORKSPACE]` to temporarily start in the single-view Panels layout with its persistent icon rail. The override takes precedence over saved workspace choices until you change Layout in Settings. From then on, the editor uses each workspace’s saved choice.

- The left activity bar switches between **Explorer**, **Search**, and **Source Control**.
- The center contains file tabs, the editor, and Git diff previews.
- The bottom of the center column contains an interactive terminal and Logs, with a Restart action.
- **Dev Container** manages a configured Docker Compose service. While attached to an existing container, its only actions are **Show logs** and **Detach**; terminals, Git, assistants, and language servers use the attached container.
- The optional right pane contains Codex and/or OpenCode. Its header keeps status visible alongside horizontally scrollable session controls; **Usage / status** has its own section below.
- Drag the dividers to resize the sidebar, terminal, and assistant pane. Their sizes are saved.

The UI follows the approved [interactive design](ui-mocks/ui-upgrade.html). Shared buttons, labeled fields, multiline editors, navigation rows, cards, notices, and dialogs use semantic theme roles throughout the editor and bundled addons. Controls have comfortable spacing, rounded corners, visible focus states, and distinct primary and destructive actions. **Appearance** selects Nord Light (default), Nord Dark, Glacier, or Linen and saves the choice per workspace. With no workspace open, the selection lasts until a workspace opens or the editor exits. Switching appearance preserves drafts, tabs, and running processes. GitHub offers selected Issues/PR navigation, live filtering of loaded items, grouped forms, and in-memory drafts scoped to repository and form. Addon management retains release selection, updates, local installation, restart, credentials, and uninstall. Bundled surface addons receive the resolved host theme. The terminal uses the active appearance’s exact default foreground, background, and cursor colors. Native decorations remain managed by the operating system.

## Explorer and editing

Choose a workspace from the toolbar. **Single-click** a file in Explorer to open an italic **preview tab**. Clicking another file replaces that preview in the same position. **Double-click** the file in Explorer or its tab to keep it permanently open. Editing a preview also makes it permanent. Clicking a file already open permanently selects its existing tab.

Edit in the center and use **Save**, **Ctrl+S**, or **Edit → Save** to write changes to disk. Source lines stay unwrapped; use horizontal scrolling for long lines. Syntax coloring uses a lightweight built-in tokenizer rather than compiler-backed language services.

Tabs remain in one horizontally scrollable row. Use the **⌄** open-files menu to search and select any open tab. Right-click a tab title for **Close file**, **Close others**, or **Close all**. Close others keeps the right-clicked tab. You can also close a tab with **×** or **Ctrl+W**; closing a modified file offers **Save**, **Discard**, and **Cancel**, including inactive tabs. Bulk closing asks for each modified file in tab order; Cancel stops the remaining closes, and failed saves leave the file and question open. Unsaved contents and Undo histories stay with their file while switching tabs. Search results and Source Control’s **Open file** action open permanent tabs.

### Create files and folders inline

1. Display a file in the editor, then click **New file** or **New folder** beside the Explorer title.
2. A temporary name field appears in that file's directory. Explorer expands the destination and focuses the field. If no file is open, the destination is the workspace root. For a file outside the workspace, a temporary row above the tree labels the destination path.
3. Type a single name and press **Enter** to create it on disk. Spaces and dotfiles are supported; nested paths and empty names are rejected.

**Escape**, moving focus elsewhere, switching sidebars, or changing workspaces cancels the temporary entry without creating anything. An error leaves the name available for correction. Existing files and directories are never overwritten.

Right-click a file row or a folder header (name, icon, or expand arrow) to **Rename…**, **Move to…**, or **Delete…**. Folders offer the same menu whether collapsed or expanded. Delete opens an in-app confirmation showing the target path and warnings for folder contents or unsaved edits. Click the red **Delete** button to permanently remove it, or use **Cancel**, **Escape**, or dismiss the dialog to leave it unchanged. Enter does not confirm deletion. Successfully deleted entries are removed from open tabs; deleting a symbolic link leaves its target intact.

### Search and clipboard

**Search** scans saved text files in the workspace and groups matching lines by file. Select a result to open the file and reveal the matching line with nearby context. Unreadable and non-text files are skipped.

**Ctrl+F** opens Find in the current file. Matching is case-insensitive and all matches are highlighted. Enter navigates forward, Shift+Enter navigates backward, and the arrow buttons show the active match and count. Escape closes Find.

Use **Ctrl+C** and **Ctrl+V** for the editor clipboard. **Edit** also provides Save, Copy, Paste, Find in File, and Select All.

### Column selection on macOS

Hold **Option+Command** and drag with the primary mouse button in the editor. Drag straight down or up to place insertion carets at the same visual column, or drag across columns to select a rectangle. Tabs use their displayed width, and short or empty lines stop at the line end.

Typing, pasting, **Backspace**, and **Delete** edit all carets or selected spans together. Paste inserts the entire clipboard at each target. Press **Escape** to keep just the active caret. **Command+Z** undoes a batch, and **Command+Shift+Z** redoes it.

### Restore open files

On relaunch, the editor restores the last workspace, open tabs in order, and active file. Missing or unreadable files are skipped. Launching with a different workspace argument does not restore unrelated tabs.

Files are read from disk, and restored tabs are permanent, including the last preview. Unsaved edits, cursor positions, and scroll positions are not recovered.

## Source Control

The Source Control sidebar has one repository/branch header and a Refresh icon. The commit message and **Commit staged** button stay above the scrolling file list. Status refreshes automatically every three seconds while the panel is open; background reads keep controls enabled and preserve focus, selection, group expansion, and scrolling.

| Group | Contents | Actions |
| --- | --- | --- |
| Conflicts | Files requiring resolution | Resolve in the editor, then stage the resolved file |
| Staged Changes | Content included in the next commit | Unstage through the row context menu, Space, or the group **−** button |
| Changes | Tracked changes excluded from the next commit | Stage through the row context menu, Space, or the group **+** button |
| Untracked | New files not yet added to Git | Stage through double-click, the context menu, Space, or the group **+** button |

Only nonempty groups are shown. A clean repository shows **Working tree clean**. Each compact row has four columns: **status letter**, **repository-relative path**, **+added lines**, and **-deleted lines**. Both line counts are green and aligned on the right. Status letters are M (modified), A (added), D (deleted), R (renamed), C (copied), T (type changed), U (conflict), and N (new/untracked). Hover for the full path, status description, rename source, and complete counts. A partially staged file appears in both Staged Changes and Changes with the counts for each side.

New text files show all their lines as additions and zero deletions, including a final line without a newline. Counts are calculated in the background. Binary, unreadable, and unsupported files show **+— -—**, with an explanatory tooltip.

Select a file to view its aligned **Before / After** comparison in the center. The numeric **+ / -** columns are counts; clicking them selects the file. Double-click a row or press **Space** on the focused row to stage/unstage it, or right-click for **Open file**, **Stage file**, or **Unstage file**. Group buttons apply to that group; conflicts have no bulk-stage button. Untracked files and unsupported text comparisons explain which actions are available.

For eligible tracked files, the row menu offers **Restore from HEAD** and **Stash file**. Restore confirms before discarding saved changes and requires the file’s index entry to match HEAD. Stash saves both staged and unstaged changes for that file. **Unstash latest (whole entry)** shows and applies the top stash, including all its files, and restores staging. It requires a clean index. If Git reports a conflict, the stash stays available. Save or discard unsaved editor changes to the file before restoring or stashing it, or to files in the repository before unstashing.

For eligible tracked text modifications, each hunk has a **Stage hunk** or **Unstage hunk** action. Both sides remain visible in place after the action. Staged hunks have a blue background and a **Staged** label; red/green text still identifies removed/added lines. Reversing a staged hunk applies the original patch in reverse and preserves unrelated staged content.

The comparison is a retained review snapshot. **Reload diff** loads current changes. External file/index changes and whole-file operations mark the review stale before further hunk actions. New files, deletions, renames, mode changes, symbolic links, conflicts, and binary changes use whole-file actions. Loading or failing to load a comparison keeps the center pane in review mode; it does not briefly expose the editor. Reloading the same comparison retains its scroll position.

Enter a message at the top and click **Commit staged**. Only staged content is committed; save editor edits before staging. The panel explains when committing is unavailable: missing message, no staged files, conflicts, or a Git operation in progress. Git author configuration is required. Success clears the submitted message, while preserving any new draft typed during the commit. Failure preserves the draft and displays a short notice; **…** opens selectable Git error details.

Returning to Explorer or Search shows the active editor buffer without reloading it. Returning to Source Control can show its retained diff. Selecting a file tab or closing the comparison dismisses the review.

## Terminal

The bottom panel embeds `egui_tty`, backed by Ghostty’s VT engine, with 10,000 lines of scrollback. Appearance changes apply to running sessions and preserve scrollback. ANSI colors use the widget’s light or dark palette, and applications can still use truecolor and override terminal colors with OSC sequences. Drag to select text, double-click for a word, and triple-click for a line. The mouse wheel scrolls history or goes to a full-screen program when it requests mouse reporting. Resize the panel normally; full-screen programs use their own alternate screen and restore the shell on exit.

The terminal uses an installed monospace font with Nerd/symbol fallbacks, independently of other panels. Prompt symbols such as `✗` use the installed font coverage.

Click the terminal surface to give it keyboard focus. **Tab** performs shell completion; **Shift+Tab**, **Escape**, arrows, Home/End, Insert/Delete, Page Up/Down, and F1–F12 go to the terminal. Ctrl and Alt combinations reach the shell, including **Ctrl+C** to interrupt, **Ctrl+R** to search history, and **Ctrl+W** to delete the previous word. Editor shortcuts are suspended while the terminal owns focus. Click the editor or Codex to return keyboard input there.

**Ctrl+C** interrupts even with a selection. **Ctrl+Shift+C** copies the terminal selection, and **Ctrl+Shift+V** pastes. On macOS, **Command+C** and **Command+V** use the clipboard. On Linux, **Ctrl+V** also pastes. Pasted text uses bracketed paste when requested by the shell. Application-cursor mode is respected for navigation. The terminal starts your configured shell (`$SHELL`, then your account shell, with `/bin/sh` as a fallback) interactively and loads its normal startup configuration, prompt, aliases, history, and completion. Dev Container terminals resolve the shell inside the container for the selected user. Shortcuts reserved by your Linux desktop remain controlled by the desktop. Restart is the icon at the right of the Terminal/Logs title row. Logs keeps the shell running without capturing its keys. Shell exit preserves the screen with an exit notice; startup failures stay visible and can be retried with Restart. Restart, workspace/container changes, and application shutdown close the old terminal session without stopping the container.

## Assistant addons: Codex and OpenCode

Use **Addons** in the main toolbar to enable or disable **Codex** and **OpenCode** independently. When both are enabled, use their tabs at the top of the right pane to switch. Each tab shows activity or **Waiting for you** for an approval/question. Conversations, drafts, selections, and scroll positions remain independent; work continues in an inactive tab.

Disabling an assistant stops its connection and running work and hides its tab. With both disabled, the right pane disappears and the editor gets its width back. Enabling an assistant starts its addon and restores the pane width; use its tab to select it. **Stop** inside an enabled panel leaves that panel visible so you can use **Start** again.

Enabled assistants and the selected tab are saved. Initially, Codex is enabled and OpenCode is disabled. Workspace changes stop the old connections and resume the new workspace's sessions; drafts survive switching workspaces during the current editor run. Each assistant maintains its own conversations; nothing is copied between Codex and OpenCode. Both use the same Codex-style header, session controls, usage section, message cards, approval styling, and composer. Provider-specific models, thinking choices, modes/agents, and usage values remain independent.

The composer stays below the scrolling conversation. Its input grows from three rows to at most 120px (less in short panels), then scrolls vertically; Send, Interrupt, and selectors remain outside that scroll area. Drafts and cursor focus survive streaming and resizing.

Assistant replies, proposed plans, and supplied reasoning render as Markdown, including headings, lists, links, tables, inline code, and fenced blocks such as `shell`, `bash`, Rust, and JSON. Code is selectable and has a copy control. Wide content stays inside a horizontal scroll area; unknown code languages retain a monospaced fallback. User messages and raw tool output stay literal.

`--no-addon codex` and `--no-addon opencode` suppress an addon for one launch without changing saved enablement. Repeat the option to suppress multiple addons. Use **Addons** in the toolbar for persistent visibility and lifecycle controls.

## Codex addon

The panel starts `codex app-server` and exchanges JSONL messages over stdio. **Start** and **Stop** control the connection; **Interrupt** stops an active turn. Header badges show **Ready**, **Running**, **Waiting for you**, or **Offline**, with additional details on hover.

### Sessions

On startup, Codex resumes the most recently updated saved session for the workspace, including its conversation history, or starts a new one if none is available.

- Use the session dropdown to reopen another saved workspace conversation. Its selected label is short; dropdown entries are longer, with the full title on hover.
- **+** starts a new session.
- **↻** refreshes the session list.
- **…**, when present, loads older sessions.

Session switching and creation are disabled during active work or pending user responses.

### Send, model, thinking, and mode

Type in the message box and click **Send** or press **Ctrl+Enter** while it is focused. The bottom controls appear in this order: **Model → Thinking → Mode**. They share the send row when space permits and wrap on narrow panels.

Available models, thinking levels, and modes come from the installed Codex catalog. Selections apply to the next message. A thinking level is preserved across model changes when supported; otherwise the new model's default is used. Models without thinking options show a disabled Default control. Changing mode preserves the selected thinking level.

Codex initially selects **Plan** when offered, otherwise the first returned mode. While the message box is focused and Codex is idle, **Tab** cycles modes and **Shift+Tab** cycles backward.

Open **Addons → Codex → Workspace settings** to choose **Launch security** for the current workspace. Save and restart the addon to apply the choice. **Use Codex configuration** and **No approval prompts** let Codex restore a resumed session's saved sandbox. Choose **Workspace write without approvals** to explicitly use the workspace-write sandbox when resuming. The Codex panel shows when the active session has full access.

### Replies, plans, and requests

Replies appear as message cards. Commands and file activity are expandable. Readable reasoning starts expanded and can be collapsed; your choice remains in place as text streams and completes. New turns request automatic reasoning summaries. The panel prefers a supplied summary and falls back to readable reasoning content supplied by Codex, preserving section boundaries and streamed text in live and restored conversations. An empty running reasoning item shows **Thinking…**; empty completed items are hidden. Reasoning cannot be displayed when Codex supplies neither a summary nor readable content.

Proposed plans are displayed as expanded cards and restored with session history. Completion appears in the conversation as **Plan ready**, **Response complete**, or a failure/interruption message, in addition to the header status.

When the latest plan has completed successfully and Plan mode is selected, **Go** appears beneath that plan. Click it to switch to the available Default mode and send exactly **Go** in the same session. The model, thinking level, and unsent draft are preserved. The button is disabled while busy, disconnected, awaiting your response, or when Default mode is unavailable. A failed submission restores the plan action for an explicit retry; it never resends automatically. The latest completed plan can also offer Go when reopening a saved session. Normal approval prompts still apply.

Approval requests provide Allow, Allow this session, and Decline actions. Input requests provide a response field. Codex waits for your response before continuing where required.

### Usage

Expand **Usage / status** for the session ID, model, account limits, session tokens, and context usage when supplied by Codex. Account limits refresh every minute while connected; **Refresh usage** requests an immediate update. Unsupported or unavailable account usage is shown explicitly. Token/context figures update from session events.

## OpenCode addon

The OpenCode panel and Agents workflow use a private local `opencode serve` process and your existing OpenCode configuration and provider authentication. The addon detects the selected executable's server API at startup. Startup, catalog loading, and session operations have been smoke-tested with OpenCode **1.19.5** and **2.5.1**. Configure providers using OpenCode's CLI first. Missing executables, unavailable models, connection failures, and unsupported responses appear in the panel.

To choose a different executable, open **Addons → OpenCode → Workspace settings**, set **OpenCode binary**, and click **Save settings**. Restart the addon to apply the change; saving leaves current work running. The setting is available even when the addon is disabled and is saved separately for each workspace. Leave it blank to find `opencode` on PATH. You can enter an absolute path, a command name, or a path relative to the workspace folder. For a workspace running in a Dev Container, enter the path inside that container. Paths are literal: spaces are supported, but `~`, environment variables, and shell arguments are not expanded.

- The compact session dropdown lists conversations in the current workspace. **+** creates a session, **↻** refreshes it, and **…** requests older sessions. The last selected workspace session is remembered; missing sessions fall back to a new session. **Load earlier messages** retrieves earlier history.
- **Send** or **Ctrl+Enter** submits the draft. Select the connected provider/model, supported **Thinking/variant**, and primary **Agent** beside Send. New choices prefer **Plan**, otherwise the first available primary agent. **Tab / Shift+Tab** cycles agents in the idle composer.
- Responses stream into the conversation. Supplied reasoning starts expanded and remains collapsible; tool activity is expandable. **Interrupt** stops active work. Permission and question cards use OpenCode's own responses; approvals are never supplied automatically by the editor.
- After a successful completed Plan response, **Go** selects **Build** and sends exactly `Go`, preserving your draft, model, and variant. It is unavailable during work, pending questions/approvals, disconnected streams, missing Build agents, failed turns, or cancelled turns.
- **Usage / status** shows reported tokens, cost, and model context capacity. Where session totals are unavailable, counts are labeled for loaded messages. Account quotas unavailable from OpenCode are stated explicitly. Usage refreshes every minute and on request.

Switching tabs continues processing both backends. Stream reconnects reload authoritative session state without automatically resending prompts. Disabling OpenCode or closing the editor terminates its owned server and tool process group.

## Keyboard reference

| Shortcut | Context | Action |
| --- | --- | --- |
| Cmd+S on macOS, Ctrl+S on Linux | Active document | Save the file |
| Cmd+W on macOS, Ctrl+W on Linux | Editor | Close the active tab |
| Cmd+F on macOS, Ctrl+F on Linux | Active document | Open Find |
| Enter / Shift+Enter | Find field | Next / previous match |
| Cmd+C / Cmd+X / Cmd+V on macOS, Ctrl+C / Ctrl+X / Ctrl+V on Linux | Focused editable field or document | Copy / cut / paste |
| Cmd+A on macOS, Ctrl+A on Linux | Focused editable field or document | Select all |
| Cmd+Z on macOS, Ctrl+Z on Linux | Focused editable field or document | Undo |
| Cmd+Shift+Z on macOS, Ctrl+Shift+Z or Ctrl+Y on Linux | Focused editable field or document | Redo |
| Enter | New-entry field | Create the file or folder |
| Escape | New-entry field | Cancel creation |
| Escape | Delete confirmation | Cancel deletion |
| Space | Focused Source Control file row | Stage / unstage the file |
| Tab / Shift+Tab, Escape, navigation, F1–F12 | Terminal | Send to the shell |
| Ctrl+C / Ctrl+R / Ctrl+W | Terminal | Interrupt / history search / delete previous word |
| Cmd+V on macOS, Ctrl+V on Linux, Ctrl+Shift+V on both | Terminal | Paste |
| Cmd+C on macOS, Ctrl+Shift+C on both | Terminal | Copy terminal selection |
| Ctrl+Enter | Codex or OpenCode message box | Send |
| Tab / Shift+Tab | Idle assistant message box | Next / previous Codex mode or OpenCode agent |

## Source organization

The editor and executable addons compile as separate Cargo projects:

- `src/editor/mod.rs` owns application state and coordinates the window. Its sibling modules separate layout/sidebar routing, document lifecycle and preview state, tab rendering, clipboard and close-dialog actions, document path changes, text rendering, Explorer, inline creation, confirmed deletion, search/Find, shell rendering, and persistence.
- `src/browser/` hosts the shared editor session, embeds its browser client, and transports shared egui meshes, textures, input, and platform commands. Its launcher owns the sandboxed app window and temporary profile; its renderer preserves state during reloads and short disconnections. Native mode (the default, or `--ui`) uses a native eframe viewer of the same authoritative session. `src/server/` implements the separate authenticated server, automatic registration, and workspace launcher.
- `crates/addon-support/src/assistant_ui/` shares assistant headers, cards, Markdown rendering/cache, and bounded scrolling composers; provider modules adapt their own catalogs and protocol actions to these controls.
- `addons/codex/src/codex_ui/mod.rs` owns Codex panel state and connection lifecycle. Its sibling modules separate the header, transcript, composer, catalog helpers, usage, outgoing requests, incoming responses/events, message updates, indexed reasoning sections, and completed-plan/Go state.
- `src/git_ui/mod.rs` owns Source Control state. Its sibling modules separate repository access/status parsing, numeric diff statistics and new-file line counting (`stats`), independent status/operation/review requests (`actions`), shared grouping and eligibility rules (`model`), fixed panel controls (`panel`), compact change rows (`file_list`), comparison rendering (`diff`, `diff_rows`), byte-preserving patch parsing (`patch_model`), retained reviews (`review`), file/index validation (`fingerprint`), hunk application (`patch`), and presentation helpers. Git tests live in `src/git_ui/tests.rs` and `src/git_ui/tests/`.
- `addons/opencode/src/opencode_ui/` separates OpenCode lifecycle, catalogs, sessions, events, approvals, composer, conversation, and usage. `addons/opencode/src/opencode_server/` owns background HTTP/SSE workers and server cleanup. `src/addons/` owns the generic docks, addon lifecycle, and UI surface input/rendering.
- Editor tests are grouped by feature under `src/editor/tests/`. Codex tests cover panel layout, selection helpers, history, and event routing in `addons/codex/src/codex_ui/tests.rs`.

Other top-level modules provide the shared theme/icons, settings, terminal process lifecycle and system font discovery, syntax coloring, and addon host services. Panel methods preserve their widget scopes and IDs; implementation details remain private to their feature module.

See [PRODUCT.md](PRODUCT.md) for the current product scope and [PLAN.md](PLAN.md) for implementation and validation notes.

After `cargo build`, `python3 scripts/browser-smoke.py` checks the actual app window, profile isolation, renderer sandbox, editing/saving, clipboard, external links, reloads, terminal input, display scaling, and window-close cleanup. It requires a desktop session, installed Chromium with working sandbox support, Python 3.11+, `websocket-client`, and Pillow. It attaches a test debugger through a temporary launcher shim; the normal launcher does not enable remote debugging. To include built assistant panels without connecting their backends, add `--addon addons/codex --addon addons/opencode`. The screenshot is saved to `target/browser-smoke.png`. `python3 scripts/server-smoke.py` additionally checks the hub on a network IP over ordinary HTTP, both editor modes, shared unsaved state, controller handoff, multiple viewers, remote terminal input, and gateway shutdown/restart. `python3 scripts/workspace-smoke.py` tests adding/starting/stopping workspaces and reattaching to unsaved headless sessions entirely through the browser, without desktop access for editor processes. Both server smoke tests use temporary logins and data directories. Their screenshots are saved to `target/debug/server-smoke.png` and `target/debug/workspace-smoke.png`.

After `cargo build --release --bins`, `python3 scripts/native-smoke.py` checks idle native-window redraws, keyboard editing/saving, and clean shutdown on an X11 desktop, including Cinnamon. It requires `libXdamage` and `libXtst` and uses temporary application data. Pass `--baseline /path/to/previous/focus-editor` to compare redraw rates and editor/compositor CPU on the same desktop. The native backend continues processing terminal, addon, and remote activity on its session worker; unchanged backend frames do not request window repaints.

### File breadcrumbs and symbol navigation

The row below the editor tabs shows the current file and its enclosing symbols.
Click a folder to browse its children, the filename to search document symbols,
or an enclosing symbol to jump to its declaration. In the symbol picker, use
Up/Down and Enter to select, or Escape to dismiss. Symbols follow unsaved edits.
File breadcrumbs work without a language server and for every text-file type.

### Language addons and Problems

Install **Rust** (`lsp-rust`) and/or **Python** (`lsp-python`) from **Addons**.
A language server only runs when its addon is installed and enabled. The addon
owns server installation, configuration, and process cleanup. The existing
extension-based syntax coloring remains available without addons, including `.pyi`.

Both addons provide autocomplete, type checking, linting, formatting, and document
symbols. Autocomplete follows typing after 300 ms, or use **Ctrl+Space**. Use
Up/Down to select, Enter/Tab to accept, and Escape to dismiss. Right-click the
editor and choose **Format Document**; formatting changes the buffer in one undo
step and does not save it automatically. Completion currently inserts plain text;
interactive snippets are not supported.

For Python files, the status bar shows whether the language server is
initializing, ready, unavailable, or failed. Hover over the status for startup
details. The editor context menu lists navigation commands for the symbol at
the caret. Use **F12** for Go to Definition, **Shift+F12** for Find References,
or **Ctrl+F12** for Go to Type Definition. The menu explains unavailable
commands. References and multiple definitions appear in a selectable list.

The **Problems** tab beside Terminal and Logs lists reported errors and warnings
with their source, file, and position. Filter the list or click a problem to open
its location. Red error and amber warning dots and straight underlines mark
visible source lines; hover an underline for its message. Editing invalidates old
results, and stopping/disabling a language addon clears its problems.

On first use, the addon automatically installs missing server dependencies:

- Rust uses rust-analyzer, Cargo/Clippy checks on save, and rustfmt. Install a Rust
  toolchain with rustup first; the addon adds missing language-tool components.
- Python uses pylsp/Jedi, mypy type checking on save, Pyflakes/pycodestyle linting,
  and autopep8 formatting. Provide Python 3.9+ with `venv` support and either `ensurepip` or pip with `--python` support. The addon reuses
  a compatible environment or installs pinned direct dependencies in private
  workspace addon storage. A project `.venv` is detected for analysis; an explicit
  interpreter may be set in `[addon_state.lsp-python]` as `interpreter`.

For a connected Dev Container, installation and execution happen inside the
container, using its configured user. Containers also need `setsid` and `flock`
(normally from `util-linux`). Python tooling is installed in managed workspace
container storage. Existing-container attachment uses the container user’s
application data directory under `focus-editor/workspaces/<id>/addon-data/lsp-python/`;
host executable paths are not copied into the container.
Files outside the mounted workspace use local tools. Installation failures show
progress/error details and **Retry** in the addon panel or filename symbol menu;
backend diagnostics appear under Logs → Addons.

Optional overrides belong in the workspace's saved `settings.toml` (close the
application before editing it):

```toml
[lsp]
enabled = true

[lsp.servers.lsp-python]
command = "/path/to/venv/bin/pylsp"
args = []

# Only needed if multiple enabled addons claim this extension:
[lsp.providers]
py = "lsp-python"
```

An explicit command override bypasses provisioning; its environment must contain
the required plugins. Existing custom `[lsp.rust]` and `[lsp.python]` commands
are imported into addon overrides. `[lsp].enabled = false` disables all language
servers. When multiple addons claim a file extension, choose one in the editor's
context menu; the selection is saved per workspace.

Only one server runs per editor instance, tracking open buffers of its language,
including inactive unsaved files. Switching languages waits for server cleanup.
Edits synchronize after 500 ms. Completion and formatting flush the current
buffer first, and navigation also flushes edits in other tracked buffers.
Ready servers stop after two minutes without document/caret/picker
activity. Opening the picker or editing restarts an idle server. Files larger
than 1 MiB skip language features. Server frames are bounded to 3 MiB, symbols
and diagnostics to 20,000 entries, and displayed completion candidates to 200.
Problems rows and source markers render only their visible content.

Rust project discovery and checks are enabled, with two analysis workers and
cache priming disabled. Expensive checks run on save; inexpensive server syntax
and lint results may arrive sooner. External servers have no hard OS memory
ceiling. Rename, quick fixes, semantic highlighting, and VS Code
extension compatibility are outside this integration.


After building the addons, `python3 scripts/language-smoke.py --fake` exercises
both bridges without downloads; add `--fake-container` to test remote command
and process cleanup with a Docker shim. Omit `--fake` to exercise real servers
and automatic provisioning in temporary storage, or pass `--rust-server` /
`--python-server` for existing installations. `--data-root /tmp/focus-language-tools`
preserves downloaded test dependencies between runs. Real Dev Container smoke
tests still require a Docker daemon and suitable container toolchains.

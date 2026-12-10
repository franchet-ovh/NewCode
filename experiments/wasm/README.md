# Experimental WebAssembly editor

Open the bundled sample and try typing, selecting text, scrolling, and resizing
the window. Changes live in memory until you reload or close the page. The demo
has a single plain-text view. Workspace files and saving, terminals, addons,
and Dev Containers are unavailable.

The demo runs the egui frame loop, text editing, and Glow rendering code in
WebAssembly in the browser. The browser provides input events and a WebGL 2
context. A static HTTP server serves the assets, and the demo needs no Rust
backend. The regular Focus Editor browser mode also uses WebGL 2, with a
JavaScript renderer and a Rust backend that owns the editor state and handles
workspace operations. The native app uses Glow with desktop OpenGL.
WebAssembly determines where the Rust code executes. WebGL 2 or desktop OpenGL
provides access to GPU acceleration when supported by the graphics driver.

## Download and run

In GitHub Actions, open a successful **Experimental WebAssembly build** run and
download the **focus-wasm** artifact from the Artifacts section. GitHub requires
sign-in for artifact downloads. A maintainer can start a build using
**Run workflow** once the workflow is available on the default branch.

Extract the ZIP and serve its contents from the directory containing
`index.html`. The commands below use `unzip` and Python 3.

```sh
unzip focus-wasm.zip -d focus-wasm
cd focus-wasm
python3 -m http.server 8000 --bind 127.0.0.1
```

Open `http://127.0.0.1:8000/` in Chromium or Firefox with WebAssembly and WebGL 2
enabled. Static hosting needs to serve the JavaScript module and its companion
WASM from the same directory and serve `.wasm` as `application/wasm`. Use HTTP
or HTTPS for module loading. On a shared host, use HTTPS for browser features
that require a secure context, such as clipboard access.

## Build locally

Install rustup and Python 3.11 or newer. Run the following commands from the
repository root.

```sh
rustup toolchain install 1.100.1 --profile minimal --target wasm32-unknown-unknown
cargo +1.100.1 install --locked wasm-bindgen-cli --version 0.2.130
bash experiments/wasm/build.sh
python3 -m http.server 8000 --bind 127.0.0.1 --directory dist/wasm
```

The build uses the repository lockfile. If it changes, install the CLI version
that matches its `wasm-bindgen` crate. The build script checks this version.

## Compare with native and regular browser mode

1. Use the same computer, monitor refresh rate, display scale, editor viewport
   dimensions, and normal browser zoom. Record the OS, browser versions, GPU,
   driver, whether rendering uses hardware or software, and where the Rust
   backend for regular browser mode is running. Use localhost for the first
   comparison. Record network conditions for remote sessions separately.
2. Open the artifact's `sample.txt` in the same version of Focus Editor in
   native mode (`--ui`) and regular browser mode (`--browser`). Select the Light
   appearance, collapse side panels where possible, and use the WASM tab at
   the same editor viewport size. Start each run with the original sample.
3. Compare text and caret placement, line numbers, selection, and clipping.
   Use the same sequence in each mode. Type a short phrase on the first line,
   select a word with the keyboard and then with a drag, scroll to the end and
   back, scroll horizontally on a long line, and resize the editor.
4. Repeat the sequence several times. Use a frame timeline during scrolling and
   resizing. Use browser Performance recordings for browser modes and a
   compositor or graphics profiler for native mode. For comparable
   input-to-paint measurements, use a high-frame-rate recording that captures
   both the keypress and its first visible update in all three modes. Record
   the median and slowest runs alongside any visible stalls.

The WASM demo runs a smaller workload than the full editor. Browser transport,
editor chrome, and enabled features can all affect the comparison.

# chipstream-web

A Bevy music player for WebAssembly and native Linux using [chipstream-bevy](https://github.com/h1romas4/chipstream).

![chipstream-web piano roll](assets/images/chipsb-stream-web-01.png)

🌐[Try ChipStream Player](https://chipstream.netlify.app/)

## Build

This development branch requires the `feat/output-control` branch of
[chipstream](https://github.com/h1romas4/chipstream) checked out at
`../chipstream` for the unreleased `OutputControl` API. Space pauses the
entire mix and piano roll. Click or press Space to start or resume.

### Native Linux

Install [Rustup](https://rustup.rs/), a C++ compiler and the
[Bevy Linux dependencies](https://github.com/bevyengine/bevy/blob/main/docs/linux_dependencies.md)
including ALSA and Wayland development headers. From the project root:

```sh
cargo run --release
# Without the winter scene:
cargo run --release --no-default-features
```

The player uses Wayland when `WAYLAND_DISPLAY` is set and otherwise
supports X11. Bevy Audio uses the default output device. The native player
currently plays the bundled VGM; file drops are available in the Web build.
Press W, A, S or D for sound effects. The native binary embeds Noto Sans JP;
include its [license](assets/fonts/OFL.txt) when redistributing it.

### WebAssembly

Playback starts inside a browser gesture. Pausing the mix does not suspend
the browser audio context.

Install [Rustup](https://rustup.rs/), Clang with WebAssembly support, and
[Trunk](https://trunk-rs.github.io/trunk/).

Make sure `clang++` is on `PATH` and the project path contains no spaces.
Rustup installs the pinned nightly toolchain, `rust-src`, and the WebAssembly target automatically.

Download and extract the atomics-enabled sysroot from the
[ymfm-sys v0.6.0 release](https://github.com/h1romas4/ymfm-sys/releases/tag/v0.6.0)
from the project root.

**Linux / macOS:**

```sh
curl -fL https://github.com/h1romas4/ymfm-sys/releases/download/v0.6.0/wasm32-unknown-unknown-libcxx-atomics.tar.gz -o wasm-sysroot.tar.gz &&
mkdir -p toolchain &&
tar -xzf wasm-sysroot.tar.gz -C toolchain &&
rm wasm-sysroot.tar.gz
```

**Windows (PowerShell):**

```powershell
Invoke-WebRequest -Uri https://github.com/h1romas4/ymfm-sys/releases/download/v0.6.0/wasm32-unknown-unknown-libcxx-atomics.zip -OutFile wasm-sysroot.zip
Expand-Archive -Path wasm-sysroot.zip -DestinationPath toolchain -Force
Remove-Item wasm-sysroot.zip
```

```powershell
winget install CLANG.CLANG
$llvm = "C:\Program Files\LLVM\bin"
$userPath = [Environment]::GetEnvironmentVariable("Path", "User")
if ($userPath -notlike "*$llvm*") {
    [Environment]::SetEnvironmentVariable("Path", "$userPath;$llvm", "User")
}
$env:Path += ";$llvm"
```

The resulting directory must be `toolchain/wasm32-unknown-unknown-libcxx-atomics/`.
The release also provides checksums for both archives.

```sh
cargo install --locked trunk --version 0.22.2
trunk build --release
```

The release build runs `wasm-opt` and is written to `dist/`. To build and
serve locally without `wasm-opt`:

```sh
trunk serve --open
```

For deployment, serve `dist/` over HTTPS with the following headers:

```text
Cross-Origin-Opener-Policy: same-origin
Cross-Origin-Embedder-Policy: require-corp
Cross-Origin-Resource-Policy: same-site
```

`trunk serve` configures these headers for local development.
Use `trunk serve --release` to serve an optimized release build.

### Browser automation in Codespaces

The Ubuntu 24.04 development container installs the pinned Rust toolchain,
Trunk, the WebAssembly C++ sysroot, Playwright, and Chromium. Rebuild an
existing codespace to apply the configuration. Cargo's cache and build outputs
are placed under `/tmp` to save workspace storage; they may need to be rebuilt
after a container restart. The Playwright Node.js module is available by setting:

```sh
export NODE_PATH="$HOME/.local/share/chipstream-playwright/node_modules"
```

With `trunk serve --release` running, Playwright can access the application at
`http://127.0.0.1:8080/` from inside the codespace. The Simple Browser may not
provide the cross-origin isolation required by the application.

### Christmas snowfall

The `christmas-snow` feature is enabled by default. Snowflakes fall through the
3D scene against a starry night sky with slowly drifting clouds, independently
of playback. To disable the winter scene, build or serve without default features:

```sh
trunk build --release --no-default-features
trunk serve --open --no-default-features
```

## License

BSD-3-Clause

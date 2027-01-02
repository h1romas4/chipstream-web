# chipstream-web

A Bevy music player for WebAssembly and desktop using [chipstream-bevy](https://github.com/h1romas4/chipstream).

![chipstream-web piano roll](assets/images/chipsb-stream-web-01.png)

🌐[Try ChipStream Player](https://chipstream.netlify.app/)

## Player controls

- Drop VGM, VGZ, MDX, XGM v1 or S98 files onto the window or canvas. Each
  drop replaces the playlist. Playback starts on click or Space, then
  advances automatically in the order supplied by the file manager.
- Include any PDX banks named by MDX songs and optional
  `ym2608_adpcm_rom.bin` or `yrw801.rom` for YM2608 or YMF278B playback in
  the **same drop**. The player does not search neighboring files. The YMF278B
  ROM is applied without checking for embedded ROM blocks; embedded blocks
  are applied during playback.
- Press Right to skip to the next song, including while paused. Click outside
  the panel to return keyboard focus to the player.
- Adjust master and chip gain, use M/S to mute or solo, and click a voice's
  color swatch to enter or leave practice mode. W/A/S/D trigger sound effects.

## Build

The player uses published [chipstream](https://github.com/h1romas4/chipstream)
crates from crates.io.
Space pauses the entire mix and piano roll. Click or press Space to start or resume.

### WebAssembly

Playback starts inside a browser gesture. Pausing the mix does not suspend
the browser audio context.

Install [Rustup](https://rustup.rs/), Clang with WebAssembly support, and
[Trunk](https://trunk-rs.github.io/trunk/).

Make sure `clang++` is on `PATH` and the project path contains no spaces.
Rustup installs the pinned nightly toolchain, `rust-src`, and the WebAssembly target automatically.

Download and extract the atomics-enabled sysroot from the
[ymfm-sys v0.7.0 release](https://github.com/h1romas4/ymfm-sys/releases/tag/v0.7.0)
from the project root.

**Linux / macOS:**

```sh
curl -fL https://github.com/h1romas4/ymfm-sys/releases/download/v0.7.0/wasm32-unknown-unknown-libcxx-atomics.tar.gz -o wasm-sysroot.tar.gz &&
mkdir -p toolchain &&
tar -xzf wasm-sysroot.tar.gz -C toolchain &&
rm wasm-sysroot.tar.gz
```

**Windows (PowerShell):**

```powershell
Invoke-WebRequest -Uri https://github.com/h1romas4/ymfm-sys/releases/download/v0.7.0/wasm32-unknown-unknown-libcxx-atomics.zip -OutFile wasm-sysroot.zip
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

Trunk uses the `wasm-release` Cargo profile for release builds. Direct Cargo
builds targeting WebAssembly should use `--profile wasm-release`; native
`--release` builds use optimization level 3.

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

### Native Linux

Install [Rustup](https://rustup.rs/), a C++ compiler and the
[Bevy Linux dependencies](https://github.com/bevyengine/bevy/blob/main/docs/linux_dependencies.md)
including ALSA and Wayland development headers. From the project root:

```sh
cargo run --release
# With the winter scene:
cargo run --release --features christmas-snow
# Load files in the given order; click or press Space to start:
cargo run --release -- song1.vgm song2.mdx bank.pdx
```

Command-line files follow the same rules as a drop: unsupported extensions are
ignored, and PDX banks and the optional rhythm ROM must be explicitly supplied.
With no file arguments, the bundled demo is loaded.

The player uses Wayland when `WAYLAND_DISPLAY` is set and otherwise
supports X11. Wayland drops use `guth-wayland-dnd` for local file URIs;
other native backends use Bevy's file-drop events. Bevy Audio uses the
default output device. The native binary embeds Noto Sans JP;
include its [license](assets/fonts/OFL.txt) when redistributing it.

Native desktop builds use `bevy_window_chrome` for dark window controls and
include its Lucide caption icon [license](assets/fonts/LUCIDE_LICENSE.txt).

#### Install the Linux desktop launcher

Run these commands from the project root with `desktop-file-utils` installed.
The installed launcher uses the absolute path to the binary, so the desktop
session does not need `~/.cargo/bin` on its `PATH`.

```sh
cargo install --path . --locked --root "$HOME/.cargo"
data_home="${XDG_DATA_HOME:-$HOME/.local/share}"
install -Dm644 assets/favicon.svg "$data_home/icons/hicolor/scalable/apps/chipstream-player.svg"
desktop-file-install --dir="$data_home/applications" \
  --set-key=Exec --set-value="\"$HOME/.cargo/bin/chipstream-player\"" \
  assets/chipstream-player.desktop
```

### Christmas snowfall

The optional `christmas-snow` feature adds snowflakes to the 3D scene against a
starry night sky with slowly drifting clouds, independently of playback. Enable
it when building or serving:

```sh
trunk build --release --features christmas-snow
trunk serve --open --features christmas-snow
```

## License

BSD-3-Clause

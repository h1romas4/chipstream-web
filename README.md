# chipstream-web

A Bevy/WebAssembly example using [chipstream-bevy](https://github.com/h1romas4/chipstream).

![chipstream-web piano roll](assets/images/chipsb-stream-web-01.png)

🌐[Try ChipStream Player](https://chipstream.netlify.app/)

## Build

Install [Rustup](https://rustup.rs/), Clang with WebAssembly support, and
[Trunk](https://trunkrs.dev/).

Make sure `clang++` is on `PATH` and the project path contains no spaces.
Rustup installs the pinned nightly toolchain, `rust-src`, and the WebAssembly target automatically.

```sh
cargo install --locked trunk --version 0.22.2
trunk build --release
```

The build is written to `dist/`. To build and serve locally instead:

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

### Christmas snowfall

Snow is disabled by default. To enable it, build or serve with the
`christmas-snow` feature. Snowflakes fall in the 3D scene and move independently
of playback:

```sh
trunk build --release --features christmas-snow
trunk serve --open --features christmas-snow
```

Omit the feature and rebuild to disable the effect.

## License

BSD-3-Clause

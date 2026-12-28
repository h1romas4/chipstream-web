#!/usr/bin/env bash
set -euo pipefail

tools="$HOME/.local/share/chipstream-web-tools"
sysroot="toolchain/wasm32-unknown-unknown-libcxx-atomics"
rustup_init="$(mktemp)"
trunk_archive="$(mktemp)"
sysroot_archive="$(mktemp)"
trap 'rm -f "$rustup_init" "$trunk_archive" "$sysroot_archive"' EXIT

sudo -A apt-get update
sudo -A apt-get install -y clang git-lfs lld pkg-config libssl-dev

curl --fail --location --retry 3 https://sh.rustup.rs --output "$rustup_init"
CARGO_HOME="$tools" sh "$rustup_init" -y --no-modify-path --default-toolchain none
"$tools/bin/rustup" show active-toolchain

if [[ "$(uname -m)" != x86_64 ]]; then
    echo "The configured Trunk binary requires an x86_64 development container." >&2
    exit 1
fi
curl --fail --location --retry 3 \
    https://github.com/trunk-rs/trunk/releases/download/v0.22.2/trunk-x86_64-unknown-linux-gnu.tar.gz \
    --output "$trunk_archive"
echo "26fca8a9952e46cd7d8b8b9a2e2c1786c090fc14b8e10b6678ab4d0f9f1a385f  $trunk_archive" | sha256sum --check
tar -xzf "$trunk_archive" -C "$tools/bin" trunk
"$tools/bin/trunk" --version

if [[ -e "$sysroot" ]]; then
    test -f "$sysroot/lib/libstdc++.a"
else
    curl --fail --location --retry 3 \
        https://github.com/h1romas4/ymfm-sys/releases/download/v0.6.0/wasm32-unknown-unknown-libcxx-atomics.tar.gz \
        --output "$sysroot_archive"
    echo "8cc10f5f374d78cee5e69f78443bd7539ff3d7039fc77ed1765efabdec07c0cf  $sysroot_archive" | sha256sum --check
    mkdir -p toolchain
    tar -xzf "$sysroot_archive" -C toolchain
    test -f "$sysroot/lib/libstdc++.a"
fi

npm install --prefix "$HOME/.local/share/chipstream-playwright" playwright@1.66.1
playwright="$HOME/.local/share/chipstream-playwright/node_modules/.bin/playwright"
sudo -A env "PATH=$PATH" "$playwright" install-deps chromium
"$playwright" install chromium

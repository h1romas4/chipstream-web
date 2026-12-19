#!/bin/sh
set -eu

toolchain_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
exec clang++ \
    --target=wasm32-unknown-unknown \
    "--sysroot=$toolchain_dir/wasm32-unknown-unknown-libcxx-atomics" \
    -D__OpenBSD__ -D__WASM32_UNKNOWN_UNKNOWN__ -matomics -mbulk-memory "$@"

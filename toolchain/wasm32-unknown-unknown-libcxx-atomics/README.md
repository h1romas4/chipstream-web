# wasm32-unknown-unknown libc++ sysroot (atomics)

This sysroot is an experimental shared-memory variant for `ymfm-sys`. It was
built from [wasm32-unknown-unknown-libcxx](https://github.com/maximmaxim345/wasm32-unknown-unknown-libcxx)
commit `a35a38c853a7de7b8838845bdadf69d1483c7e94`, the same source as the
regular sysroot, using Clang 21.1.8 and LLVM tools 21.1.8.

The upstream CMake project was configured with:

```sh
cmake -G Ninja -S . -B build-atomics \
  -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_INSTALL_PREFIX=/absolute/path/to/install \
  -DLLVM_TOOLCHAIN_PREFIX=/path/to/llvm/bin/ \
  -DPython3_EXECUTABLE=/path/to/python3 \
  -DCMAKE_C_FLAGS="-matomics -mbulk-memory" \
  -DCMAKE_CXX_FLAGS="-matomics -mbulk-memory" \
  -DCMAKE_ASM_FLAGS="-matomics -mbulk-memory"
cmake --build build-atomics
cmake --install build-atomics
```

The [manual sysroot build workflow](https://github.com/h1romas4/ymfm-sys/blob/main/.github/workflows/build-wasm-sysroots.yml)
records this procedure and builds both variants as downloadable artifacts.

Only the headers, static libraries, and licenses included in the regular sysroot
were copied from the installation. All archives were successfully linked
together with `--shared-memory` and `--whole-archive`; unresolved symbols were
allowed for this linker compatibility check.

The upstream configuration disables libc++ and libc++abi thread support.
Atomics-enabled compilation and the linker check do not establish thread safety.
The `ymfm-sys` build script selects this sysroot when Cargo reports Rust
atomics or they are explicitly enabled in Rust flags. It has not yet been
tested with AudioWorklet.

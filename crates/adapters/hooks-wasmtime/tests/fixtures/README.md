# Hook test fixtures

Each subdirectory is a `wasm32-wasip2` component crate that `scripts/build_hooks.sh` builds by
glob (no workflow edit for a new one). The runtime tests (`tests/sandbox.rs`) read the built
components from `RUSTDRIVE_HOOK_FIXTURES`; with it set, a missing fixture fails its test instead
of skipping it. The crates share this directory's workspace and lock file, outside the main
workspace; `wit-bindgen` is pinned to the version of the `wit-bindgen` CLI in
`.github/workflows/hooks.yml`.

| Crate | What it is for |
|---|---|
| `probe` | Implements the upload-hook world and acts on the file's name: accept, reject, a fuel loop (`spin`), a slow loop (`slow`, stopped by the epoch deadline), memory growth (`grow`), a trap, reads up to the cap, writes, a write naming the reserved `system.labels` namespace, a fetch of the cloud metadata address, `get-metadata`, a log flood and a flood of empty lines. See its `src/lib.rs`. |
| `wrong-world` | Exports `pre-commit` with another signature and no `post-commit`: validation names the mismatch. |
| `socket-import` | Implements the world but opens a TCP socket, so it imports `wasi:sockets`: validation refuses it. |

Build and run them locally:

```sh
rustup target add wasm32-wasip2
scripts/build_hooks.sh build/hooks
RUSTDRIVE_HOOK_FIXTURES="$PWD/build/hooks" cargo test -p rustdrive-hooks-wasmtime
```

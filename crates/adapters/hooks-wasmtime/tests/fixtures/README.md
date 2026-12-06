# Hook test fixtures

Each subdirectory is a `wasm32-wasip2` component crate that `scripts/build_hooks.sh` builds by
glob (no workflow edit for a new one). The runtime tests read the built components from
`RUSTDRIVE_HOOK_FIXTURES`; with it set, a missing fixture fails its test instead of skipping it.
W2-HOOK-RUNTIME adds the fixtures.

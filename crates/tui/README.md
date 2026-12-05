# rustdrive-tui

The interactive terminal UI, `rustdrive tui`, on [Termite](https://github.com/vanedaltro/termite). Built into the `rustdrive` binary only with its `tui` cargo feature.

- Architecture, keys, errors and tests: [docs/tui.md](../../docs/tui.md).
- Termite pin and license: [TERMITE_LICENSE.md](TERMITE_LICENSE.md).

```sh
cargo test -p rustdrive-tui
cargo run -p rustdrive --features tui -- tui --demo
```

# qevranta_wallet_app

The Qevranta Wallet app: a Flutter front end (Dart UI, Rust FFI bridge, in-process
Tor) for the `qevranta-wallet` library. It is the desktop and Android shell for
shielded ZMR (Zecnero) and ZEC (Zcash).

- `lib/` — Dart UI and services
- `rust/` — the flutter_rust_bridge bridge crate
- `rust/tor-embedded/` — the in-process Tor client (Arti), built as a static lib
- `test/` — widget and unit tests (`flutter test`)

Run `flutter analyze lib` and `flutter test` from this directory. The project is
part of the public repository at https://github.com/qevranta/qevranta_wallet; see
the root [README](../README.md) for build steps and release notes.

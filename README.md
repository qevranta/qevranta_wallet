# Qevranta Wallet

Qevranta Wallet is a non-custodial, Tor-routed wallet for shielded ZMR (Zecnero). Your keys are created and kept on your device. Qevranta does not hold your funds or your recovery phrase.

> **Status:** 0.2.0. Platforms: Windows, Android, Linux (beta). Zecnero wallets not linked from zecnero.org are community projects. Qevranta is built from the official Zecnero libraries; relationships and provenance are documented below.

## Features

- Create a wallet and back up its 24-word recovery phrase
- Send and receive shielded ZMR, with QR codes for addresses
- Balances and transaction history
- Tor routing built into the app itself (no external Tor binary), with a killswitch that blocks all wallet traffic unless Tor is connected
- Mining payouts: view mined balances and shield them with one tap (optional auto-shield)
- Built-in node directory, or connect your own node
- Lock screen, device lock, re-authentication for sensitive actions, and clipboard protection
- Encrypted seed backup files with a separate backup passphrase

## Security model

- Keys are created and kept on your device. They are never sent to Qevranta.
- All wallet network traffic goes through Tor. If Tor is not connected, the killswitch blocks traffic instead of connecting directly — there is no clearnet fallback.
- A liveness probe continuously verifies the Tor connection; a dead connection is detected and blocked within seconds.
- Your passphrase is stretched with Argon2id. Wallet data is sealed with XChaCha20-Poly1305.
- Your 24-word recovery phrase is the only backup. Anyone with it can spend your funds. If you lose it, nobody can recover the funds, including the developers.
- Do not share your recovery phrase, wallet files or logs.

## Report a vulnerability

Email **qevranta@tuta.com**. Don't open a public issue. Encrypt the message if you can, using the release key below. See [SECURITY.md](SECURITY.md).

## Release key

Fingerprint: `62AF 996F 0EA7 01BA 7150 38DC 46F1 4232 130D 49E4`

The public key is in this repository as [Qevranta_Releases_Public.asc](Qevranta_Releases_Public.asc).

## Install (prebuilt)

All artifacts and checksums are on the [Releases](https://github.com/qevranta/qevranta_wallet/releases) page. Verify every download against `SHA256SUMS.txt` and its signature (`SHA256SUMS.txt.sha256.asc`, made with the release key above):

```powershell
gpg --import Qevranta_Releases_Public.asc
gpg --verify SHA256SUMS.txt.sha256.asc SHA256SUMS.txt
certutil -hashfile <downloaded-file> SHA256
```

The hash output must match the corresponding line in `SHA256SUMS.txt`. If any check fails, delete the file.

### Windows
- `QevrantaSetup-0.2.0.exe` — installer (Start menu, uninstaller). Or `Qevranta-0.2.0-win64-portable.zip` — extract anywhere, run `qevranta_wallet.exe`.
- Windows SmartScreen may warn about an unknown publisher, because the build is not code-signed. Only continue if the signature and hash checks both passed.
- Uninstalling never touches your wallet data (`%LOCALAPPDATA%\zecnero_wallet`).

### Android
- `Qevranta-0.2.0.apk` — universal APK. Enable "install unknown apps" for your browser/file manager, then install.
- Signed with a dedicated 30-year key. Verify the certificate (apksigner or any APK-info app):
  ```
  SHA-256: B0:CE:9A:24:20:CD:DD:7A:03:B8:95:F8:4C:71:A2:7D:F8:6F:C3:B6:C2:C2:DB:26:E3:EB:59:A9:73:F2:30:87
  ```

### Linux (beta)
- `Qevranta-0.2.0-x86_64.AppImage` — `chmod +x` and run (most desktop environments let you double-click).
- Beta: fully built from the same source and its Tor stack is verified end-to-end, but the desktop UI has not yet been tested on physical Linux hardware. Built against glibc 2.35 (Ubuntu 22.04 era).

## Build from source

### Requirements

- Flutter 3.50.x (stable) for your target platform. The app requires Dart `^3.14.2`.
- Windows: Visual Studio 2022 with the "Desktop development with C++" workload and a Windows 10/11 SDK; Rust 1.88+ (MSVC toolchain).
- Linux: clang, cmake, ninja-build, pkg-config, libgtk-3-dev, liblzma-dev, libstdc++-12-dev; Rust 1.88+.
- Android: Android SDK + NDK; release builds need your own signing keystore configured in `android/key.properties`.
- Git

### Steps

```powershell
git clone https://github.com/qevranta/qevranta_wallet.git
cd qevranta_wallet\zecnero_wallet_app\rust\tor-embedded
cargo build --release          # IMPORTANT: build the Tor staticlib FIRST
cd ..\..
flutter pub get
flutter build windows --release
```

Tor (arti) is compiled into the app itself — there is no external Tor binary and no fetch step. The `cargo build --release` inside `rust/tor-embedded` must run before the Flutter build; the app links the resulting static library and the build fails otherwise. Linux: use `flutter build linux --release` instead. Android: `flutter build apk --release`.

Release builds are written to the `build/` directory of your platform's runner (e.g. `zecnero_wallet_app\build\windows\x64\runner\Release\`). Debug builds are not for distribution.

## Project layout

```
zecnero_wallet_app/        Flutter app (Windows, Linux, Android)
  lib/                     Dart UI and services
  rust/                    Rust bridge crate (flutter_rust_bridge)
  rust/tor-embedded/       In-process Tor client used on all platforms
  windows/ linux/ android/ Platform runners and build config
zecnero-core/              Wallet service layer used by the app
zecnero-wallet/            Wallet library and CLI (Zecnero)
vendor/zcash_protocol/     Vendored consensus constants (patched)
patches/                   Patches applied to upstream crates
```

## Third-party components

- [zecnero-wallet](zecnero-wallet/README.md) and `zecnero-core`: MIT OR Apache-2.0 (wallet library), MIT (core)
- `zcash_protocol` (vendored and patched): MIT OR Apache-2.0, see [vendor/zcash_protocol](vendor/zcash_protocol)
- Arti, the Tor Project's Rust Tor client: its own license
- Flutter, Dart packages, and `flutter_rust_bridge`: their own licenses

See `THIRD_PARTY.md` for the full list, once it's added.

## License

MIT. See [LICENSE](LICENSE). Components in `zecnero-wallet/` and `vendor/` keep their own licenses as described above.

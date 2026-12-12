# Qevranta Wallet

Qevranta Wallet is a non-custodial, Tor-routed wallet for shielded ZMR (Zecnero). Your keys are created and kept on your device. Qevranta does not hold your funds or your recovery phrase.

> **Status:** early release, 0.1.0. Zecnero Mainnet has not launched, and Testnet coins have no value. Test on Testnet first.

## Features

- Create a wallet and back up its 24-word recovery phrase
- Send and receive shielded ZMR, with QR codes for addresses
- Balances and transaction history
- Tor status indicator and a killswitch that blocks wallet traffic when Tor is not running
- Lock screen, device lock, re-authentication for sensitive actions, and clipboard protection
- Windows desktop and Android

## Security model

- Keys are created and kept on your device. They are never sent to Qevranta.
- Wallet network traffic goes through Tor. If Tor is not running, the killswitch blocks traffic instead of connecting directly.
- Your passphrase is stretched with Argon2id. Wallet data is sealed with XChaCha20-Poly1305.
- Your 24-word recovery phrase is the only backup. Anyone with it can spend your funds. If you lose it, nobody can recover the funds, including the developers.
- Do not share your recovery phrase, wallet files or logs.

## Report a vulnerability

Email **qevranta@tuta.com**. Don't open a public issue. Encrypt the message if you can, using the release key below. See [SECURITY.md](SECURITY.md).

## Release key

Fingerprint: `62AF 996F 0EA7 01BA 7150 38DC 46F1 4232 130D 49E4`

The public key is in this repository as [Qevranta_Releases_Public.asc](Qevranta_Releases_Public.asc).

## Install (Windows, prebuilt)

1. From the [Releases](https://github.com/qevranta/qevranta_wallet/releases) page, download the zip, its `.sha256` file, its `.sha256.asc` signature, and `Qevranta_Releases_Public.asc`.
2. Verify the signature. This needs [Gpg4win](https://www.gpg4win.org/):

   ```powershell
   gpg --import Qevranta_Releases_Public.asc
   gpg --fingerprint 62AF996F0EA701BA715038DC46F14232130D49E4
   gpg --verify qevranta_wallet-windows-x64-v0.1.0.zip.sha256.asc qevranta_wallet-windows-x64-v0.1.0.zip.sha256
   ```

   The fingerprint must match the value above exactly. `gpg --verify` must report a good signature from the Qevranta release key. If either check fails, don't run the app.
3. Check the zip hash:

   ```powershell
   (Get-FileHash .\qevranta_wallet-windows-x64-v0.1.0.zip -Algorithm SHA256).Hash.ToLower()
   ```

   The output must match the first value in the `.sha256` file. If it doesn't, delete the zip.
4. Extract the zip and run `qevranta_wallet.exe` from the extracted folder.

Windows SmartScreen may warn about an unknown publisher, because the build is not code-signed. Only continue if the signature and hash checks both passed.

## Build from source

### Requirements

- Windows 10 or 11, x64
- Flutter 3.50.2 (stable) with Windows desktop enabled. The app requires Dart `^3.14.2`.
- Visual Studio 2022 with the "Desktop development with C++" workload and a Windows 10/11 SDK
- Rust 1.88 or newer, using the MSVC toolchain
- Git

### Steps

```powershell
git clone https://github.com/qevranta/qevranta_wallet.git
cd qevranta_wallet\zecnero_wallet_app
flutter pub get
powershell -NoProfile -ExecutionPolicy Bypass -File ..\scripts\fetch-arti.ps1
flutter build windows --release
```

The `fetch-arti.ps1` step builds the Tor client, arti 2.8.0, from crates.io. It takes a few minutes and stages `windows\bin\arti.exe`. Without that file, the Windows app's Tor client won't start, and the killswitch blocks traffic.

The release build is written to `zecnero_wallet_app\build\windows\x64\runner\Release\`. Run `qevranta_wallet.exe` from there. Debug builds are not for distribution.

## Project layout

```
zecnero_wallet_app/   Flutter app (Windows, Android)
  lib/                Dart UI and services
  rust/               Rust bridge crate (flutter_rust_bridge)
  rust/tor-embedded/  Tor client for Android
  windows/            Windows runner and build config
zecnero-core/         Wallet service layer used by the app
zecnero-wallet/       Wallet library and CLI (Zecnero)
vendor/zcash_protocol/ Vendored consensus constants (patched)
patches/              Patches applied to upstream crates
scripts/              Helper scripts (fetch-arti.ps1)
```

## Third-party components

- [zecnero-wallet](zecnero-wallet/README.md) and `zecnero-core`: MIT OR Apache-2.0 (wallet library), MIT (core)
- `zcash_protocol` (vendored and patched): MIT OR Apache-2.0, see [vendor/zcash_protocol](vendor/zcash_protocol)
- Arti, the Tor Project's Rust Tor client: its own license
- Flutter, Dart packages, and `flutter_rust_bridge`: their own licenses

See `THIRD_PARTY.md` for the full list, once it's added.

## License

MIT. See [LICENSE](LICENSE). Components in `zecnero-wallet/` and `vendor/` keep their own licenses as described above.
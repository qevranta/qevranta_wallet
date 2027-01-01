<p align="center">
  <img src="QevrantaLogo2.png" alt="Qevranta Wallet — privacy &amp; security crypto wallet" width="480">
</p>

# Qevranta Wallet

Qevranta Wallet is a non-custodial, Tor-routed wallet for shielded ZMR (Zecnero) and ZEC (Zcash). Your keys are created and kept on your device. Qevranta does not hold your funds or your recovery phrase.

> **Qevranta Wallet is an independent, community-built project. It is not an official Zecnero wallet, and it is not affiliated with, endorsed by, or maintained by the Zecnero project.** See [Relationship to the Zecnero project](#relationship-to-the-zecnero-project) below.

> **Status:** 0.3.1. Platforms: Windows, Android, Linux (beta).
> 0.3.1 adds **lightwalletd compact-block sync** — a gRPC indexer path that scans compact blocks instead of whole blocks, with unconfirmed incoming payments shown from the mempool — and a preview of **ZEC post-quantum transparent** (ZIP 273/274/333, testnet only), alongside a large round of bug and security fixes. Next up: **Monero (XMR) support in 0.4.0**.
> Zecnero wallets not linked from zecnero.org are community projects. Qevranta is built from the official Zecnero libraries; relationships and provenance are documented below.

## Relationship to the Zecnero project and Zcash Foundation

- **Qevranta Wallet is independent software.** It is not developed, operated, reviewed, or endorsed by the Zecnero project or Zcash Foundation, its maintainers, or the operators of zecnero.org. Nothing in this repository or in the app should be read as an official Zecnero product.
- **It is built on the official open-source Zecnero libraries.** `qevranta-wallet/` in this repository is the upstream Zecnero wallet library, vendored with its original license intact (renamed `qevranta-wallet`; the upstream tree keeps its own LICENSE). 
- **The ZMR and ZEC coin marks** are used only to identify which currency a wallet holds (for example, next to a balance), which the respective projects permit for third-party wallets. Qevranta's name, icons, and branding are Qevranta's own.

## Features

- **Two coins, one app.** ZMR (Zecnero) and ZEC (Zcash) wallets live side by side; the wallet list sorts by coin and shows each wallet's coin.
- Create a ZMR or ZEC wallet and back up its 24-word recovery phrase
- Send and receive shielded coins, with QR codes for addresses
- Balances and transaction history
- **ZEC Ironwood (NU6.3) support** — the second Orchard-protocol pool, visible in the balance and spendable, with a "Shield balance to Ironwood" action
- **Compact-block sync (lightwalletd)** — sync from a gRPC indexer that serves compact blocks (trial-decrypted on your device), instead of downloading whole blocks from a node over JSON-RPC. Turn it on in Settings; point it at the Qevranta indexer or your own `.onion` indexer. The node stays authoritative for branch checks, sends, broadcasts and transparent lookups
- **Incoming (unconfirmed)** — payments still in the mempool are decrypted with your keys and shown on Home, without being written to the wallet file or counted in the balance
- **ZEC post-quantum transparent (preview, testnet only)** — receive to a ZEC post-quantum transparent address (ZIP 273/274/333, R2 unified address). Off by default; built only with `--dart-define=PQ_RECEIVE_PREVIEW=true`. ZEC only — ZMR gets no PQ work
- **In-app swap** between ZMR and ZEC, with third-party providers (Trocador and SageSwap, routed over the wallet's own Tor connection). Qevranta is not the swap provider and cannot reverse or recover a swap; provider and swap ID are shown in the app and recorded alongside your transactions for recovery
- Tor routing built into the app itself (no external Tor binary), with a killswitch that blocks all wallet traffic unless Tor is connected
- Built-in node directory with a Qevranta .onion preset per coin and network (ZMR mainnet, ZMR testnet, ZEC mainnet), or connect your own node
- Mining payouts (ZMR): view mined balances and shield them with one tap (optional auto-shield)
- Lock screen, device lock, re-authentication for sensitive actions, and clipboard protection
- Encrypted seed backup files with a separate backup passphrase
- **Reveal your recovery phrase** in Settings (passphrase-gated, masked until tapped, auto-hides)

## Security model

- Keys are created and kept on your device. They are never sent to Qevranta.
- All wallet network traffic goes through Tor. If Tor is not connected, the killswitch blocks traffic instead of connecting directly — there is no clearnet fallback.
- A liveness probe continuously verifies the Tor connection; a dead connection is detected and blocked within seconds.
- Your passphrase is stretched with Argon2id. Wallet data is sealed with XChaCha20-Poly1305. Wallet files written with weaker KDF settings are re-sealed on open.
- Your 24-word recovery phrase is the only backup. Anyone with it can spend your funds. If you lose it, nobody can recover the funds, including the developers.
- Encrypted seed backups reject a weak or repetitive backup passphrase and record their KDF parameters in the envelope.
- The wallet file lock refuses a symlink at the lock name, and the passphrase check is rate-limited (five wrong attempts, then a one-minute lockout) with the same lockout for backup passphrase guessing.
- The indexer is treated as untrusted: hash links, branch id and tree sizes are checked, gRPC messages are capped, and stdout/stderr strings are redacted of proxy credentials.
- Do not share your recovery phrase, wallet files or logs.
- 
## Testers wanted

Qevranta Wallet is pre-1.0 and we want people to try it and tell us what breaks. Small amounts only — the app has not been independently audited.

How to help:

- Download a build from the [Releases](https://github.com/qevranta/qevranta_wallet/releases) page (Windows, Android, Linux) and install it.
- Run the checklist below with a **small** amount on each coin. Report anything that looks wrong, even if it is just "slow" or "confusing".
- Send feedback through GitHub [Issues](https://github.com/qevranta/qevranta_wallet/issues) — bug reports and feature requests are both welcome. For anything sensitive, see [Report a vulnerability](#report-a-vulnerability).
- Windows build has been more thoroughly tested then Linux or Android. Windows create, restore, send, receive, and swap are have all confirmed working. 

**What to test for 0.3.1**

- Sync from scratch with the indexer on, on both coins: does the compact-block scan finish, and how does it compare with node sync?
- With the indexer on, receive a payment and check it appears under "Incoming (unconfirmed)" before confirmation, then moves into the balance.
- Leave the indexer address empty (Qevranta indexer) and set your own `.onion` indexer with a port; confirm a bad address is refused.
- Turn the indexer off: the wallet must go back to syncing from the node, and must not start a send without one.
- ZEC testnet only, `PQ_RECEIVE_PREVIEW=true` build: receive to the PQ test address, then sync the same seed and birthday through the node and through the indexer and compare the post-quantum balance and history.
- Bug fixes and hardening: re-check anything you reported in 0.3.0 — the wallet now refuses a weak KDF, a symlinked lock file, an oversized indexer message, and a repetitive backup passphrase.
- Which node/broadcast path still depends on the node — confirm a send is refused when the wallet has no node selected, with the indexer on.

Please **do not** post recovery phrases, wallet files, or wallet logs publicly. Logs and screenshots can contain address or transaction details — redact them before filing an issue.

## Known limitations

- **ZEC swap and ZEC sync depend on third-party nodes** — either the built-in Qevranta onion node or your own node. A node that is down or out of sync will block that coin's operations.
- **Indexer sync is new and not device-tested yet.** Compact-block sync, the mempool "Incoming (unconfirmed)" card, and fallback to the last good height when the indexer is unreachable are covered by unit tests and a fix list, not by a live scan on a device. Indexer addresses must currently be `.onion` with a port; clearnet nodes and indexers are not accepted yet (planned).
- **ZEC post-quantum transparent is a testnet preview and is off by default.** It needs a build made with `--dart-define=PQ_RECEIVE_PREVIEW=true`. PQ addresses are public (they are transparent), so reuse is opt-in with a consent screen. PQ spends are experimental and deferred to a later release; PQ change to a PQ receiver and PQ recipients are outside the preview. ZMR gets no PQ work.
- **The indexer is untrusted.** Chain links, branch id and tree sizes are checked, but there is no proof-of-work check; the node stays the authority for branch checks, sends, broadcasts and transparent lookups.
- **Swaps are with third-party providers** (Trocador, SageSwap and their partner exchanges; SageSwap does not support any of our coins at this time). They see the swap details. Qevranta does not custody, reverse or insure a swap. More providers are planned with Monero integration.
- **Android builds are experimental.** The device lock on Android is a screen gate rather than key protection.
- **Windows builds are not code-signed** (SmartScreen may warn).
- **Linux builds are beta** and have not yet been tested on physical Linux hardware.
- **Deleting a wallet is not a secure erase.** The encrypted wallet file is overwritten then removed, but flash storage and copy-on-write filesystems may keep old blocks. The remaining bytes are ciphertext.
- **No per-coin storage folders yet** — wallets of both coins share one data folder; a per-coin layout is planned.
- **Wallet data location** is `%LOCALAPPDATA%\qevranta_wallets` on Windows (migrated automatically from the older `zecnero_wallet` folder on first launch).

## Roadmap

- **Monero (XMR) support — next, in 0.4.0**
- **More swap partners**
- **Post-quantum transparent beyond the preview** (mainnet issuance, PQ change and recipients; PQ spend in a later release)
- **gRPC capability beyond sync** — send, broadcast and transparent lookups stay on the node JSON-RPC by design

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
- `QevrantaSetup-0.3.1.exe` — installer (Start menu, uninstaller). Or `Qevranta-0.3.1-win64-portable.zip` — extract anywhere, run `qevranta_wallet.exe`.
- Windows SmartScreen may warn about an unknown publisher, because the build is not code-signed. Only continue if the signature and hash checks both passed.
- Uninstalling never touches your wallet data (`%LOCALAPPDATA%\qevranta_wallets`).

### Android
- `Qevranta-0.3.1.apk` — universal APK. Enable "install unknown apps" for your browser/file manager, then install.
- Signed with a dedicated 30-year key. Verify the certificate (apksigner or any APK-info app):
  ```
  SHA-256: B0:CE:9A:24:20:CD:DD:7A:03:B8:95:F8:4C:71:A2:7D:F8:6F:C3:B6:C2:C2:DB:26:E3:EB:59:A9:73:F2:30:87
  ```

### Linux (beta)
- `Qevranta-0.3.1-x86_64.AppImage` — `chmod +x` and run (most desktop environments let you double-click).
- Beta: fully built from the same source and its Tor stack is verified end-to-end, but the desktop UI has not yet been tested on physical Linux hardware. Built against glibc 2.35 (Ubuntu 22.04 era).

## Release notes — 0.3.1

### Lightwalletd compact-block sync

Syncing no longer has to download every whole block from a node. With an indexer selected in Settings, the wallet streams **compact blocks** from a lightwalletd-compatible gRPC server (Tor `.onion` only) and trial-decrypts the Sapling, Orchard and Ironwood outputs on your device.

- **The node is still the authority.** gRPC is used for bulk block sync only. Branch-id checks, sends, broadcasts, the chain tip, transparent lookups and the mempool stay on the node's JSON-RPC.
- **Untrusted indexer checks.** Block hash links, the consensus branch id (from the wallet's own `params::branch_id_for`, never the indexer's `chainName`) and commitment-tree sizes are verified.
- **Incoming (unconfirmed).** After a sync on the indexer path the wallet reads the mempool, decrypts outputs addressed to it and shows them in an "Incoming (unconfirmed)" card. Nothing is persisted and the confirmed balance is unchanged.
- **Your own indexer.** Settings → Indexer address takes a `.onion` host and port (empty = the Qevranta indexer), validated before saving. Clearnet indexers are not accepted yet.
- **Fallback.** If the indexer is unreachable the wallet stays at its last good height; progress reads "Scanning compact block" while the indexer path is active.

### ZEC post-quantum transparent — testnet preview

ZEC gains a preview of the post-quantum transparent address scheme (ZIP 273/274/316 Revision 2/333). ZEC only — ZMR gets none of this work.

- **Off by default.** It exists only in builds made with `--dart-define=PQ_RECEIVE_PREVIEW=true` and is hidden on mainnet.
- **Receive.** Receive → PQ test shows an R2 unified address carrying a ZIP 333 PQ P2SH receiver. The address is public, so reuse requires an explicit consent that is remembered; a seeded-wallet UIVK export omits the PQ list before consent.
- **Balances and history.** Confirmed PQ receipts and spends are tracked separately from the shielded and transparent totals and are never selected by an ordinary send, shield or exchange. Full-node and compact scans agree through reorgs.
- **Spending is experimental and deferred** to a later release; PQ change to a PQ receiver and PQ recipients are outside the preview.

### Bug fixes

- A pending send settles only once its block is final (20 deep); a reorg that removes the block leaves it pending with its inputs locked and the next sync broadcasts it again.
- The balance counts a pending send's change once, not twice.
- A transaction too large for the node (HTTP 413) frees its inputs at once; send/sweep/shield/move-to-orchard retry with fewer inputs; `serve` records such a withdrawal as rejected and keeps the smaller input cap for the session.
- Transparent sends and sweeps stay within the input cap; coin selection, shielded sends and multisig refuse amounts above the money supply.
- `--node own` reads `zecnerod`'s cookie where a new install writes it and never a Zcash Zebra node's.
- Orchard and transparent payments no longer load or download the Sapling parameters.
- A passphrase change that fails to save keeps the old passphrase.
- A failed sync does not consume the send preview; expired previews are swept.
- Orchard and Ironwood notes are selected together in one spend.
- Multisig: `create` and `broadcast` fetch only the transactions they spend; `create` pays Orchard addresses with Orchard change; inputs stay within the fee cap.

### Security fixes

- The wallet refuses a KDF below the current floor and re-seals files written with weaker Argon2id settings on open.
- The passphrase check verifies against the wallet file's own AEAD and is rate-limited: five wrong attempts then a one-minute lockout; the same lockout applies to backup-passphrase guessing.
- Encrypted seed backups reject a weak or repetitive passphrase and bound and record the envelope's KDF parameters.
- The wallet file lock opens the lock name with `O_NOFOLLOW` in the canonical parent directory; the atomic-write temp file uses `create_new` and a random suffix.
- gRPC messages are capped (4 MiB decoding limit) so an oversized CompactBlock cannot be decoded without bound.
- The indexer's chain-link, branch-id and tree-size claims are checked; a wrong branch id is refused and a tree-size mismatch does not advance the checkpoint.
- Proxy credentials are redacted from anything the app prints.
- Poisoned locks recover instead of panicking; indexer calls run off the wallet lock; the node route is rebuilt after a Tor toggle.
- The `.onion` host check is exact.

## Build from source

### Requirements

- Flutter 3.50.x (stable) for your target platform. The app requires Dart `^3.14.2`.
- Windows: Visual Studio 2022 with the "Desktop development with C++" workload and a Windows 10/11 SDK; Rust 1.91+ (MSVC toolchain).
- Linux: clang, cmake, ninja-build, pkg-config, libgtk-3-dev, liblzma-dev, libstdc++-12-dev; Rust 1.91+.
- Android: Android SDK + NDK; release builds need your own signing keystore configured in `android/key.properties`.
- Git

### Steps

```powershell
git clone https://github.com/qevranta/qevranta_wallet.git
cd qevranta_wallet\qevranta_wallet_app\rust\tor-embedded
cargo build --release          # IMPORTANT: build the Tor staticlib FIRST
cd ..\..
flutter pub get
flutter build windows --release
```

Tor (arti) is compiled into the app itself — there is no external Tor binary and no fetch step. The `cargo build --release` inside `rust/tor-embedded` must run before the Flutter build; the app links the resulting static library and the build fails otherwise. Linux: use `flutter build linux --release` instead. Android: `flutter build apk --release`.

Release builds are written to the `build/` directory of your platform's runner (e.g. `qevranta_wallet_app\build\windows\x64\runner\Release\`). Debug builds are not for distribution.

## Project layout

```
qevranta_wallet_app/       Flutter app (Windows, Linux, Android) — Qevranta 
  lib/                     Dart UI and services — Qevranta 
  rust/                    Rust bridge crate (flutter_rust_bridge) — Qevranta 
  rust/tor-embedded/       In-process Tor client used on all platforms — Qevranta wrapper around Arti
  rust_builder/            Build glue from the flutter_rust_bridge template — upstream, do not edit
  windows/ linux/ android/ Platform runners and build config — Qevranta 
qevranta-core/             Qevranta wallet service layer built on qevranta-wallet
qevranta-wallet/           Wallet library and CLI — upstream Zecnero, vendored, do not edit
qevranta-lightwalletd/     gRPC lightwalletd client (compact blocks, mempool) — Qevranta
vendor/zcash_protocol/     Zcash-family consensus constants (vendored) — do not edit
patches/                   Patches applied to upstream crates (see PROVENANCE.md for authorship)
```

See [PROVENANCE.md](PROVENANCE.md) for the folder-by-folder provenance table
(author, origin, license, and exactly what Qevranta changed).

The vendored upstream trees keep their own original READMEs, docs, and licenses, exactly as published by the Zecnero project; they are not edited by Qevranta. All patching is isolated under `patches/`.

## Third-party components

- [qevranta-wallet](qevranta-wallet/README.md) and `qevranta-core`: MIT OR Apache-2.0 (wallet library), MIT (core)
- `zcash_protocol` (vendored and patched): MIT OR Apache-2.0, see [vendor/zcash_protocol](vendor/zcash_protocol)
- Arti, the Tor Project's Rust Tor client: its own license
- Flutter, Dart packages, and `flutter_rust_bridge`: their own licenses

See [THIRD_PARTY.md](THIRD_PARTY.md) for the full list.

## License

MIT. See [LICENSE](LICENSE). Components in `qevranta-wallet/` and `vendor/` keep their own licenses as described above.

# Third-party components and licenses

Qevranta Wallet is MIT-licensed (see [LICENSE](LICENSE)). It incorporates
third-party code under the licenses listed here. Each component keeps its own
license and copyright notice in its source tree. This file summarizes; the
authoritative text is always the license file shipped with the component.

## Provenance at a glance

| Component | Origin | License | Vendored? |
|---|---|---|---|
| qevranta-wallet/ | Upstream Zecnero wallet library (gitlab.com/zecnero), renamed to qevranta-wallet; the upstream tree keeps its own LICENSE | MIT OR Apache-2.0 | Yes, vendored, do not edit; Qevranta changes live in `patches/` |
| qevranta-core/ | Qevranta-authored service layer over qevranta-wallet | MIT | Qevranta code |
| vendor/zcash_protocol/ | Upstream `zcash_protocol` 0.11.0, patched by Qevranta (see PROVENANCE.md) | MIT OR Apache-2.0 | Yes, vendored — see [PROVENANCE.md](PROVENANCE.md) |
| vendor/zcash_primitives/ | Upstream `zcash_primitives` 0.31.1 | MIT OR Apache-2.0 | Yes, vendored |
| vendor/zcash_address/ | Upstream `zcash_address` 0.15.1 | MIT OR Apache-2.0 | Yes, vendored |
| qevranta-lightwalletd/ | Qevranta gRPC client for lightwalletd-compatible indexers (tonic, tokio); vendors the upstream lightwallet-protocol protos (v0.7.0, commit f32801f2), `protoc` from `protoc-bin-vendored` | MIT | Qevranta code |
| qevranta-lightwalletd/ | Qevranta gRPC client for lightwalletd-compatible indexers; vendors the upstream lightwallet-protocol protos (v0.7.0, commit f32801f2), `protoc` from `protoc-bin-vendored` | MIT | Qevranta code |
| Arti (arti-client 0.48.0, tor-rtcompat 0.48.0) | The Tor Project (crates.io) | MIT OR Apache-2.0 | No (crates.io) |
| zcash_proofs, orchard, sapling-crypto, zcash_transparent, zcash_script, zcash_note_encryption | Electric Coin Company / Zcash community (crates.io) | MIT OR Apache-2.0 | No (crates.io) |
| ureq, serde, serde_json, argon2, chacha20poly1305, zeroize | crates.io authors | MIT / Apache-2.0 (per crate) | No (crates.io) |
| Flutter, Dart, flutter_rust_bridge | Google / Irachi (pub.dev, crates.io) | Per-component, mostly BSD-3-Clause / MIT / Apache-2.0 | No (SDK/pub) |
| Material Icons / Material Design assets | Google | Apache-2.0 | Bundled via Flutter |
| Trocador, SageSwap (swap providers) | Third-party services — **not** code shipped in this repository | N/A (service terms) | No (network services) |

**Clarification:** qevranta-wallet is the upstream Zecnero wallet library,
vendored with its upstream license intact (the folder/crate is named
`qevranta-wallet`; the upstream LICENSE is unchanged). `qevranta-core` is
Qevranta's own MIT-licensed service layer built on top of that library —
Qevranta code, not upstream. Qevranta Wallet as a whole is independent
software and is not an official Zecnero product; see
[README.md](README.md#relationship-to-the-zecnero-project).

## Rust dependencies

Consensus constants (branch IDs, activation heights, address prefixes, coin
type) come from the vendored `zcash_protocol` in `vendor/zcash_protocol/`, and
the Zcash family crates it belongs to. Both Rust workspaces pin them to the
vendored copies with a `[patch.crates-io]` directive; see `Cargo.toml` at the
repository root and in `qevranta_wallet_app/rust/Cargo.toml`:

- `vendor/zcash_protocol/` — `zcash_protocol` 0.12.1, patched additively by
  Qevranta (see [PROVENANCE.md](PROVENANCE.md) for authorship and
  `patches/` for the diffs)
- `vendor/zcash_primitives/` — `zcash_primitives` 0.32.0
- `vendor/zcash_address/` — `zcash_address` 0.15.1

The wallet (`qevranta-wallet`) draws on the Zcash crates directly: `zcash_protocol`,
`zcash_primitives`, `zcash_proofs`, `zcash_transparent`, `zcash_address`,
`zcash_script`, `zcash_note_encryption`, `orchard` 0.16.0 and `sapling-crypto` 0.9.
These provide the transparent, Sapling, Orchard and Ironwood protocol support
(Qevranta's Ironwood/NU6.3 and ZEC NU8 work is Qevranta code on top of them, not
a change to their licenses).

Tor on every platform is provided by the Tor Project's Arti client
(`arti-client = 0.48.0`, `tor-rtcompat = 0.48.0`), compiled into the app
via `qevranta_wallet_app/rust/tor-embedded/`. Arti and its `tor-*` crates are
dual-licensed MIT OR Apache-2.0 by The Tor Project; the full dependency graph,
including transitives, is recorded in the `Cargo.lock` files at the repository
root, in `qevranta-wallet/`, and in `qevranta_wallet_app/rust/tor-embedded/`.

All other Rust crates in the `Cargo.lock` files retain the licenses declared on
crates.io by their authors; the vast majority are MIT OR Apache-2.0 or MIT.
Unusual or proprietary terms, if any are introduced, will be listed here
explicitly. `cargo license` or `cargo about` can generate a complete
machine-checked inventory at any time using the committed lock files.

### Swap providers (network services, not code)

The in-app swap feature talks directly to third-party swap providers over the
wallet's own Tor connection (no Qevranta server in between):

- **Trocador** (aggregator, `https://trocador.app/api/`)
- **SageSwap** (`https://sageswap.io/api/v1/`)

No provider code is bundled in this repository; the app only makes network
requests to their public APIs and displays the offers they return. Qevranta is
not the swap provider and cannot reverse or recover a swap. Using a swap sends
the swap details (deposit/payout addresses, amount, network) to the chosen
provider — see the README's Known limitations.

## Flutter / Dart dependencies

Direct dependencies (from `pubspec.yaml`, versions pinned in `pubspec.lock`):

- `flutter`, `flutter_localizations` — Flutter SDK (BSD-3-Clause, Google)
- `material_ui` 1.13.0 — Material 3 widgets (pub.dev)
- `cupertino_icons` 1.0.8 — MIT
- `flutter_rust_bridge` 2.13.0 — MIT, the Dart/Rust bridge generator
- `qr_flutter` 4.1.0 (and `qr` 3.0.3) — BSD-3-Clause / MIT, QR rendering
- `path` 1.9.1, `path_provider` 2.1.6 (plus platform implementations) — BSD-3-Clause
- `file_selector` 1.1.0 (plus platform implementations) — BSD-3-Clause
- `rust_lib_qevranta_wallet_app` — the Rust bridge crate bundled in this repo, MIT (Qevranta)

Transitive dependencies are recorded in `pubspec.lock` and follow the standard
pub.dev licenses of their respective publishers.

## Fonts and assets

- No bundled third-party fonts beyond those provided by the operating system
  or the Flutter SDK's default Material font stack.
- The ZMR coin mark (`assets/brand/zmr_coin_64.png`, `zmr_coin_128.png`) comes
  from the Zecnero brand kit and is used only to identify the currency, as
  permitted for third-party wallets. ZMR, Zecnero, and the Zecnero coin mark
  belong to the Zecnero project.
- The ZEC coin mark (`assets/brand/zec_coin_64.png`) is used only to identify
  the Zcash currency. ZEC, Zcash, and the Zcash coin mark belong to the Zcash
  project.
- All Qevranta name, icon, logo, and brand assets are © Qevranta.
- Material Icons are licensed by Google under Apache-2.0 and bundled by Flutter.

## Compliance notes

- Apache-2.0 components: applicable NOTICE files are retained in their source
  trees where the upstream ships them.
- Vendored trees (`qevranta-wallet/`, `vendor/`) keep their upstream READMEs,
  CONTRIBUTING guides, and license files verbatim; Qevranta does not edit them.
  All Qevranta modifications live under `patches/`.

---

*Updated for the v0.3.1 release (lightwalletd compact-block sync, ZEC post-quantum
transparent preview). Re-run the license inventory after any dependency change
and update the version-pinned entries above.*

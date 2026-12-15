# Third-party components and licenses

Qevranta Wallet is MIT-licensed (see [LICENSE](LICENSE)). It incorporates
third-party code under the licenses listed here. Each component keeps its own
license and copyright notice in its source tree. This file summarizes; the
authoritative text is always the license file shipped with the component.

## Provenance at a glance

| Component | Origin | License | Vendored? |
|---|---|---|---|
| zecnero-wallet/ | Upstream Zecnero project (gitlab.com/zecnero) | MIT OR Apache-2.0 | Yes, unmodified |
| zecnero-core/ | Qevranta-authored service layer over zecnero-wallet | MIT | Qevranta code |
| vendor/zcash_protocol/ | Upstream (patched by Qevranta via patches/) | MIT OR Apache-2.0 | Yes, patched |
| Arti (arti-client 0.48.0, tor-rtcompat 0.48.0) | The Tor Project (crates.io) | MIT OR Apache-2.0 | No (crates.io) |
| Flutter, Dart, flutter_rust_bridge | Google / Irachi (pub.dev, crates.io) | Per-component, mostly BSD-3-Clause / MIT / Apache-2.0 | No (SDK/pub) |
| Material Icons / Material Design assets | Google | Apache-2.0 | Bundled via Flutter |

**Clarification:** zecnero-wallet is the official open-source Zecnero wallet
library, vendored with its upstream license intact and unmodified.
`zecnero-core` is Qevranta's own MIT-licensed service layer built on top of
that library — Qevranta code, not upstream (provenance under verification;
see the repository history). Qevranta Wallet as a whole is independent
software and is not an official Zecnero product; see
[README.md](README.md#relationship-to-the-zecnero-project).

## Rust dependencies

Consensus constants (branch IDs, address prefixes, coin type 8733) come from
the vendored `zcash_protocol` in `vendor/zcash_protocol/`, patched via
`patches/` as needed for the ZMR network. Both Rust workspaces pin it with a
`[patch.crates-io]` directive; see `Cargo.toml` at the repository root and in
`zecnero_wallet_app/rust/`.

Tor on every platform is provided by the Tor Project's Arti client
(`arti-client = 0.48.0`, `tor-rtcompat = 0.48.0`), compiled into the app
via `zecnero_wallet_app/rust/tor-embedded/`. Arti and its `tor-*` crates are
dual-licensed MIT OR Apache-2.0 by The Tor Project; the full dependency graph,
including transitives, is recorded in the `Cargo.lock` files at the repository
root, in `zecnero-wallet/`, and in `zecnero_wallet_app/rust/tor-embedded/`.

All other Rust crates in `Cargo.lock` files retain the licenses declared on
crates.io by their authors; the vast majority are MIT OR Apache-2.0 or MIT.
Unusual or proprietary terms, if any are introduced, will be listed here
explicitly. `cargo license` or `cargo about` can generate a complete
machine-checked inventory at any time using the committed lock files.

## Flutter / Dart dependencies

Direct dependencies (from `pubspec.yaml`, versions pinned in `pubspec.lock`):

- `flutter`, `flutter_localizations` — Flutter SDK (BSD-3-Clause, Google)
- `material_ui` 1.13.0 — Material 3 widgets (pub.dev)
- `cupertino_icons` 1.0.8 — MIT
- `flutter_rust_bridge` 2.13.0 — MIT, the Dart/Rust bridge generator
- `qr_flutter` 4.1.0 (and `qr` 3.0.3) — BSD-3-Clause / MIT, QR rendering
- `path` 1.9.1, `path_provider` 2.1.6 (plus platform implementations) — BSD-3-Clause
- `file_selector` 1.1.0 (plus platform implementations) — BSD-3-Clause
- `rust_lib_zecnero_wallet_app` — the Rust bridge crate bundled in this repo, MIT (Qevranta)

Transitive dependencies are recorded in `pubspec.lock` and follow the standard
pub.dev licenses of their respective publishers.

## Fonts and assets

- No bundled third-party fonts beyond those provided by the operating system
  or the Flutter SDK's default Material font stack.
- The ZMR coin mark (`assets/brand/`) comes from the Zecnero brand kit and is
  used only to identify the currency, as permitted for third-party wallets.
  ZMR, Zecnero, and the Zecnero coin mark belong to the Zecnero project.
- All Qevranta name, icon, logo, and brand assets are © Qevranta.
- Material Icons are licensed by Google under Apache-2.0 and bundled by Flutter.

## Compliance notes

- Apache-2.0 components: applicable NOTICE files are retained in their source
  trees where the upstream ships them.
- Vendored trees (`zecnero-wallet/`, `zecnero-core/`, `vendor/zcash_protocol/`)
  keep their upstream READMEs, CONTRIBUTING guides, and license files verbatim;
  Qevranta does not edit them. All Qevranta modifications live under `patches/`.

---

*Generated for the v0.2.1 release. Re-run the license inventory after any
dependency change and update the version-pinned entries above.*

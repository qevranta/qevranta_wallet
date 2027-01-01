# Provenance

This document maps every top-level directory in the repository to its origin
and license. It supplements the project-layout section of the main
[README](README.md) and the license inventory in [THIRD_PARTY.md](THIRD_PARTY.md).

Qevranta Wallet is independent software and is not an official Zecnero product;
see [README — Relationship to the Zecnero project](README.md#relationship-to-the-zecnero-project).
Public information about the Zecnero project and its official software comes
only from zecnero.org and the Zecnero project's own repositories.

## Top-level provenance table

| Path | Origin | License | Notes |
|---|---|---|---|
| `qevranta_wallet_app/` | Qevranta original work | MIT (repository root) | Flutter app (Dart UI, platform runners), Rust FFI bridge crate (`rust/`), `rust/tor-embedded/` wrapper over the Tor Project's Arti, `rust_builder/` (cargokit build glue, upstream, not edited) |
| `qevranta-core/` | Qevranta original work | MIT | Rust service layer over the wallet library |
| `qevranta-wallet/` | Started from the open-source Zecnero wallet library; **since modified by Qevranta** | MIT OR Apache-2.0 (upstream) | The library has been extended for Zcash (ZEC) and the Ironwood pool; Qevranta changes to it are applied through `patches/` where practical |
| `vendor/zcash_protocol/` | Upstream `zcash_protocol` (v0.12.1) | MIT OR Apache-2.0 | Vendored; ZMR/ZEC network constants and Qevranta's multi-network work are applied as patches (see `patches/`) |
| `vendor/zcash_primitives/` | Upstream `zcash_primitives` (v0.32.0) | MIT OR Apache-2.0 | Vendored; Qevranta multi-network work applied as a patch |
| `vendor/zcash_address/` | Upstream `zcash_address` (v0.15.1) | MIT OR Apache-2.0 | Vendored; Qevranta multi-network work applied as a patch |
| `qevranta-lightwalletd/` | Qevranta original work | MIT | Blocking gRPC client for lightwalletd-compatible indexers: compact block range, mempool snapshot, transaction and `lightd_info`. Vendors the upstream `lightwallet-protocol` protos (v0.7.0, commit f32801f2); `protoc` comes from `protoc-bin-vendored`. No libzcash dependencies |
| `patches/` | Qevranta-authored diffs | N/A | Applied to the vendored trees so they stay diff-comparable against their upstreams |

## Notes

- **The three `zcash_*-qevranta-multi-*.patch` files in `patches/` are
  Qevranta-authored.** They carry the ZMR (Zecnero) network constants and the
  Zcash (ZEC) support this repository adds on top of the upstream crates.
- **`qevranta-wallet/` is no longer strictly unmodified upstream.** It began as
  the open-source Zecnero wallet library and has since been extended by
  Qevranta for ZEC (Zcash) support, including the Ironwood pool. Where the
  changes can be expressed as a diff they live in `patches/`; not every
  Qevranta change to this tree is currently captured as a patch.
- **`qevranta_wallet_app/`** is Qevranta's app. It bundles the upstream
  components listed in [THIRD_PARTY.md](THIRD_PARTY.md) (Arti, cargokit,
  Flutter/Dart packages) under their own licenses. The ZMR coin mark in
  `assets/brand/` comes from the Zecnero brand kit and is used only to identify
  the currency, as permitted for third-party wallets.
- **`qevranta-lightwalletd/`** is Qevranta's own crate, built on tonic/tokio
  and the vendored lightwallet-protocol protobuf definitions (upstream v0.7.0,
  commit f32801f2). It has no libzcash dependencies and is the only part of the
  wallet that speaks gRPC; the node JSON-RPC path (sends, broadcasts, tip,
  transparent lookups) is unchanged and lives in `qevranta-wallet/`.
- **`vendor/` trees** are kept as close to their published upstream releases as
  possible; the patched copies are what the build resolves through
  `[patch.crates-io]` in the workspace `Cargo.toml`.

## Maintenance

- Update this document whenever a top-level folder is added, a vendored tree is
  updated, or a patch changes.
- Re-run the vendored-tree integrity check (diff the vendored trees against
  their published upstream counterparts) after any dependency bump or re-vendor.

// qevranta-lightwalletd/src/lib.rs
//! Blocking gRPC client for a lightwalletd indexer (`CompactTxStreamer`).
//!
//! This crate is the transport layer of the compact-block sync rewrite. It
//! speaks the wire types (`cash.z.wallet.sdk.rpc`) and hands raw
//! [`pb::CompactBlock`] / [`pb::TreeState`] values upward. It deliberately does
//! not depend on `qevranta-wallet` or on any `zcash_*` crate, so it cannot drag
//! a `zcash_primitives` pin into the workspace patch set.
//!
//! The public API is blocking: the async runtime is internal (a current-thread
//! tokio runtime created on the caller's thread and entered per call), so a
//! Dart FFI thread never blocks across an async boundary.
//!
//! ```no_run
//! use qevranta_lightwalletd::{Client, SocksConfig};
//!
//! let socks = SocksConfig::new("socks5://127.0.0.1:9052");
//! let client = Client::connect("http://example.onion:9067", Some(socks))?;
//! println!("tip = {}", client.tip()?);
//! # Ok::<(), qevranta_lightwalletd::Error>(())
//! ```

mod client;
mod error;
mod socks;

pub use client::Client;
pub use error::{Error, Result};
pub use socks::SocksConfig;

/// The generated lightwallet-protocol types (`cash.z.wallet.sdk.rpc`).
pub mod pb {
    tonic::include_proto!("cash.z.wallet.sdk.rpc");
}

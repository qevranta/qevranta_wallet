//! zecnero-core -- the Rust core of the Zecnero (ZMR) wallet.
//!
//! A thin, FFI-ready service layer over the official `zecnero_wallet`
//! library (v0.4.2). The library owns keys, addresses, tx building/proving,
//! and sync; this crate adds the Cake/Stack-style service surface and (later)
//! Tor transport and our own bridge endpoint.

pub use qevranta_wallet as zec;

pub mod service;

// Re-export our own service layer at the crate root for ergonomic use.
pub use service::{
    default_path, default_path_for, public_node_config, public_node_config_for, WalletService,
};

// The authoritative public API of zecnero_wallet (from its src/lib.rs, v0.4.2).
pub use qevranta_wallet::{
    default_wallet_path, format_zmr, is_synced, is_synced_mode, node_status, parse_zmr, AddressInfo,
    AddressKind, Balance, HistoryEntry, Network, NodeMode, NodeStatus, Payment, Pool, RpcConfig,
    SeedPhrase, SendPreview, SentTransaction, SignedTransaction, SyncReport, Wallet, WalletError,
    WalletSyncState, Zatoshis, COINBASE_MATURITY, FEE_CAP, PUBLIC_NODE_URL, ZATS_PER_ZMR,
    ZECNERO_BRANCH_ID,
};
pub use qevranta_wallet::params::ZcashCoin;

pub mod backup;

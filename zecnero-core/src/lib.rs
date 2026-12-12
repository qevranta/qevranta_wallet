//! zecnero-core — the Rust core of the Zecnero (ZMR) wallet.
//!
//! A thin, FFI-ready service layer over the official `zecnero_wallet`
//! library (v0.4.2). The library owns keys, addresses, tx building/proving,
//! and sync; this crate adds the Cake/Stack-style service surface and (later)
//! Tor transport and our own bridge endpoint.

pub use zecnero_wallet as zec;

pub mod service;

// Re-export our own service layer at the crate root for ergonomic use.
pub use service::{WalletService, public_node_config, default_path};

// The authoritative public API of zecnero_wallet (from its src/lib.rs, v0.4.2).
pub use zecnero_wallet::{
    format_zmr,
    parse_zmr,
    default_wallet_path,
    is_synced,
    is_synced_mode,
    node_status,
    AddressInfo,
    AddressKind,
    Balance,
    HistoryEntry,
    NodeMode,
    NodeStatus,
    Payment,
    RpcConfig,
    SeedPhrase,
    SendPreview,
    SentTransaction,
    SignedTransaction,
    SyncReport,
    Wallet,
    WalletError,
    WalletSyncState,
    Zatoshis,
    FEE_CAP,
    COINBASE_MATURITY,
    PUBLIC_NODE_URL,
    ZATS_PER_ZMR,
    ZECNERO_BRANCH_ID,
    Network,
    Pool,
};

pub mod backup;

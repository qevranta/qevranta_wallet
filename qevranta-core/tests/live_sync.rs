//! live_sync.rs -- LIVE NETWORK TEST (runs only when asked).
//!
//! Proves the Rust core can talk to the real Zecnero testnet public node,
//! sync to a positive tip, and derive a usable testnet unified address.
//! This touches the internet, so it is `#[ignore]` by default.
//!
//! Run it with:
//!   cargo test -p zecnero-core --test live_sync -- --ignored --nocapture

use qevranta_core::{Network, RpcConfig, WalletService};

#[test]
#[ignore]
fn sync_fresh_testnet_wallet_to_positive_tip() {
    // A fresh wallet: create, sync against node.zecnero.org (testnet), and
    // confirm the node reports a real chain tip > 0.
    let mut path = std::env::temp_dir();
    path.push("zecnero-core-live-sync-testnet.wallet");
    let _ = std::fs::remove_file(&path);

    let (mut svc, _seed) = WalletService::create(
        &path,
        "correct horse battery staple for live test",
        Network::Testnet,
        RpcConfig::public(Network::Testnet).expect("testnet public node config"),
    )
    .expect("create testnet wallet");

    // Sync. This scans blocks from the tip (fresh wallet => full scan).
    let report = svc.sync().expect("sync against public node");
    println!(
        "sync report: tip={}, new_addresses={}, utxos={}",
        report.tip_height, report.new_addresses, report.utxos
    );

    // The testnet has been live since 2026-09-24, so the tip must be > 0.
    assert!(
        report.tip_height > 0,
        "expected a live testnet tip, got {}",
        report.tip_height
    );

    // A fresh wallet should have a usable unified address.
    let ua = svc.unified_address().expect("unified address after sync");
    println!("testnet unified address: {}", ua.address);
    assert!(ua.address.starts_with("nutest"));

    let _ = std::fs::remove_file(&path);
}

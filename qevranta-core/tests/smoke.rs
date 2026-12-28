//! smoke.rs -- prove the wallet core builds and runs against Zecnero's real
//! consensus constants: create a wallet on BOTH mainnet (coin 8733, `nu1...`)
//! and testnet (coin 1, `nutest...`), confirm coin types + HRPs differ, and
//! round-trip money formatting.
//!
//! We use RpcConfig::own_node (loopback) for both networks: address/key
//! derivation needs no node, and Mainnet has no public node yet.

use std::path::PathBuf;
use qevranta_core::{self as core, Network, RpcConfig, WalletService};

fn temp_wallet_path(tag: &str, n: Network) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "zecnero-core-smoke-{tag}-{}.wallet",
        network_tag(n)
    ));
    p
}

fn network_tag(n: Network) -> &'static str {
    match n {
        Network::Mainnet => "mainnet",
        Network::Testnet => "testnet",
        Network::Regtest => "regtest",
    }
}

#[test]
fn coin_type_differs_mainnet_vs_testnet() {
    let mainnet_ct = Network::Mainnet.coin_type();
    let testnet_ct = Network::Testnet.coin_type();
    assert_eq!(mainnet_ct, 8733);
    assert_eq!(testnet_ct, 1);
    assert_ne!(mainnet_ct, testnet_ct);
}

#[test]
fn create_wallet_derives_correct_hrp_on_both_networks() {
    // Mainnet: unified address must be Orchard-only, HRP "nu1".
    let path = temp_wallet_path("main", Network::Mainnet);
    let _ = std::fs::remove_file(&path);
    let (svc, seed) = WalletService::create(
        &path,
        "correct horse battery staple for test",
        Network::Mainnet,
        RpcConfig::own_node(Network::Mainnet),
    )
    .expect("mainnet wallet create");

    assert_eq!(seed.words().len(), 24);

    let ua = svc.unified_address().expect("mainnet unified address");
    assert!(
        ua.address.starts_with("nu1"),
        "mainnet unified address HRP mismatch: {}",
        ua.address
    );

    let _ = std::fs::remove_file(&path);

    // Testnet: unified address HRP "nutest".
    let path2 = temp_wallet_path("test", Network::Testnet);
    let _ = std::fs::remove_file(&path2);
    let (svc2, seed2) = WalletService::create(
        &path2,
        "correct horse battery staple for test",
        Network::Testnet,
        RpcConfig::own_node(Network::Testnet),
    )
    .expect("testnet wallet create");

    assert_eq!(seed2.words().len(), 24);

    let ua2 = svc2.unified_address().expect("testnet unified address");
    assert!(
        ua2.address.starts_with("nutest"),
        "testnet unified address HRP mismatch: {}",
        ua2.address
    );

    let _ = std::fs::remove_file(&path2);
}

#[test]
fn zmr_formatting_roundtrips() {
    use core::{format_zmr, parse_zmr};
    assert_eq!(parse_zmr("6.25").unwrap(), 625_000_000);
    assert_eq!(format_zmr(625_000_000), "6.25000000");
    assert_eq!(parse_zmr("0.00000001").unwrap(), 1);
    assert!(parse_zmr("1.000000001").is_err());
}

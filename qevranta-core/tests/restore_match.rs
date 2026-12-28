//! restore_match.rs -- LIVE KEY-COMPATIBILITY TEST (run only when asked).
//!
//! Restores a wallet from a known testnet seed and asserts the TRANSPARENT
//! mining/receive address equals the address the OFFICIAL wallet shows for the
//! same seed. Transparent addresses are a single well-defined BIP-44 key
//! (m/44'/coin'/0'/0/0), so this comparison is unambiguous.
//!
//! (Unified addresses differ even for the same seed -- full vs Orchard-only --
//!  so they are NOT the right thing to compare.)
//!
//! Usage (set locally, never share):
//!   $env:ZWALLET_TEST_SEED = "twenty four words here"
//!   $env:ZWALLET_TEST_ADDR = "nm..."  # the transparent mining address
//!   cargo test -p zecnero-core --test restore_match -- --ignored --nocapture

use qevranta_core::{Network, RpcConfig, WalletService};

#[test]
#[ignore]
fn restored_transparent_address_matches_known_expected() {
    let seed = std::env::var("ZWALLET_TEST_SEED").expect("set ZWALLET_TEST_SEED");
    let expected = std::env::var("ZWALLET_TEST_ADDR").expect("set ZWALLET_TEST_ADDR");

    let mut path = std::env::temp_dir();
    path.push("zecnero-core-restore-match-testnet.wallet");
    let _ = std::fs::remove_file(&path);

    let mut svc = WalletService::restore(
        &path,
        "correct horse battery staple for restore test",
        &seed,
        Network::Testnet,
        RpcConfig::own_node(Network::Testnet),
        None,
    )
    .expect("restore testnet wallet");

    let ta = svc.receive_address().expect("derive transparent address");
    println!("derived:  {}", ta.address);
    println!("expected: {}", expected);

    assert_eq!(
        ta.address, expected,
        "KEY MISMATCH: our BIP-44 derivation differs from the official wallet"
    );

    let _ = std::fs::remove_file(&path);
}

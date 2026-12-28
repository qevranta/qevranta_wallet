//! tip.rs -- print the current testnet tip via node_status (NO scan).
use qevranta_core::{Network, RpcConfig, WalletService};

#[test]
#[ignore]
fn print_tip_fast() {
    let s = std::env::var("ZWALLET_TEST_SEED").expect("set ZWALLET_TEST_SEED");
    let mut path = std::env::temp_dir();
    path.push("zecnero-core-tip-probe.wallet");
    let _ = std::fs::remove_file(&path);

    // No scan happens here -- instant restore.
    let svc = WalletService::restore_without_sync(
        &path,
        "probe",
        &s,
        Network::Testnet,
        RpcConfig::public(Network::Testnet).expect("config"),
        None,
    )
    .expect("restore_without_sync");

    let st = svc.node_status();
    eprintln!(
        "TIP blocks={:?} reachable={} synced={} mode_range_ok={}",
        st.blocks, st.reachable, st.synced, st.network_matches
    );

    let _ = std::fs::remove_file(&path);
}

//! send_roundtrip.rs -- LIVE SEND TEST, single sync, visible progress.

use qevranta_core::{format_zmr, parse_zmr, Network, RpcConfig, WalletService};

#[test]
#[ignore]
fn send_small_self_payment_on_testnet() {
    eprintln!("[1/4] reading env + restoring (no initial scan)...");
    let seed = std::env::var("ZWALLET_TEST_SEED").expect("set ZWALLET_TEST_SEED");
    let amount_str = std::env::var("ZWALLET_TEST_AMOUNT").unwrap_or_else(|_| "0.001".into());
    let memo =
        std::env::var("ZWALLET_TEST_MEMO").unwrap_or_else(|_| "zecnero-core send test".into());
    let amount = parse_zmr(&amount_str).expect("invalid ZWALLET_TEST_AMOUNT");
    let birthday: Option<u32> = std::env::var("ZWALLET_TEST_BIRTHDAY")
        .ok()
        .map(|s| s.trim().parse().expect("invalid ZWALLET_TEST_BIRTHDAY"));

    let mut path = std::env::temp_dir();
    path.push("zecnero-core-send-roundtrip.wallet");
    let _ = std::fs::remove_file(&path);

    // restore_without_sync does NO network work; birthday controls scan start.
    let mut svc = WalletService::restore_without_sync(
        &path,
        "correct horse battery staple for send test",
        &seed,
        Network::Testnet,
        RpcConfig::public(Network::Testnet).expect("testnet public node"),
        birthday,
    )
    .expect("restore_without_sync");
    eprintln!(
        "[1/4] restored ok (birthday {})",
        birthday.map(|b| b.to_string()).unwrap_or("1".into())
    );

    eprintln!("[2/4] ONE sync (scan from birthday)...");
    let report = svc.sync().expect("sync");
    eprintln!(
        "[2/4] synced: tip={} utxos={} done={}",
        report.tip_height, report.utxos, report.done
    );

    eprintln!("[3/4] balance...");
    let bal = svc.balance().expect("balance");
    eprintln!(
        "[3/4] spendable={} orchard={} total={}",
        format_zmr(bal.spendable),
        format_zmr(bal.orchard_spendable),
        format_zmr(bal.total)
    );

    let my_ua = svc.unified_address().expect("unified address");
    eprintln!("[3/4] to self: {}", my_ua.address);

    eprintln!("[4/4] preview + prove + sign + broadcast...");
    let preview = svc
        .preview_send_shielded(&my_ua.address, amount, Some(&memo))
        .expect("preview_send_shielded");
    eprintln!(
        "[4/4] preview: fee={} change={} notes={}",
        format_zmr(preview.fee),
        format_zmr(preview.change),
        preview.notes
    );

    let sent = svc.confirm_send(&preview).expect("confirm_send");
    eprintln!("[4/4] SENT txid={}", sent.txid);
    eprintln!("EXPLORER: https://explorer.zecnero.org/tx/{}", sent.txid);

    let _ = std::fs::remove_file(&path);
}

// qevranta-lightwalletd/examples/probe.rs
//! Connect to a lightwalletd indexer and print what it serves.
//!
//! Plaintext (a local indexer on the same box):
//!     cargo run -p qevranta-lightwalletd --example probe -- http://127.0.0.1:9067
//!
//! Through Tor (the wallet's path; a `.onion` refuses a plain connection):
//!     cargo run -p qevranta-lightwalletd --example probe -- \
//!         http://<onion>:9067 socks5://127.0.0.1:9052

use qevranta_lightwalletd::{Client, SocksConfig};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let url = args
        .next()
        .unwrap_or_else(|| "http://127.0.0.1:9067".to_string());
    let socks = args.next().map(SocksConfig::new);

    println!("connecting to {url}{}", if socks.is_some() { " via SOCKS" } else { "" });
    let client = Client::connect(&url, socks)?;

    let info = client.lightd_info()?;
    println!(
        "lightd: version={} vendor={} chainName={} branchId={} height={} protocol={} pqCompact={}",
        info.version,
        info.vendor,
        info.chain_name,
        info.consensus_branch_id,
        info.block_height,
        info.lightwallet_protocol_version,
        info.pq_compact_support,
    );

    let tip = client.tip()?;
    println!("tip = {tip}");

    // Stream three blocks ending at the tip, and report what each carries.
    let from = tip.saturating_sub(2);
    let mut seen = 0u32;
    client.block_range(from, tip, |b| {
        let orchard: usize = b.vtx.iter().map(|t| t.actions.len()).sum();
        let ironwood: usize = b.vtx.iter().map(|t| t.ironwood_actions.len()).sum();
        let sapling_out: usize = b.vtx.iter().map(|t| t.outputs.len()).sum();
        let sizes = b.chain_metadata.unwrap_or_default();
        println!(
            "block {} hash={} txs={} saplingOut={} orchardActions={} ironwoodActions={} \
             treeSizes=(s:{}, o:{}, i:{})",
            b.height,
            hex::encode(&b.hash),
            b.vtx.len(),
            sapling_out,
            orchard,
            ironwood,
            sizes.sapling_commitment_tree_size,
            sizes.orchard_commitment_tree_size,
            sizes.ironwood_commitment_tree_size,
        );
        seen += 1;
        Ok(())
    })?;
    println!("streamed {seen} blocks");

    let ts = client.tree_state(tip)?;
    println!(
        "treeState {}: sapling={} orchard={} ironwood={}",
        ts.height,
        ts.sapling_tree.len() / 2,
        ts.orchard_tree.len() / 2,
        ts.ironwood_tree.len() / 2,
    );

    Ok(())
}

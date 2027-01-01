// qevranta-lightwalletd/tests/wire.rs
// Pins the wire shape the wallet will depend on. A proto regression here is a
// silent money-loss bug (notes that never trial-decrypt), so freeze it.

use qevranta_lightwalletd::pb;

/// `connect` is called from the app's FFI threads, which have no Tokio runtime.
/// It must build the lazy channel without a round trip and without panicking.
#[test]
fn connect_works_on_a_plain_thread() {
    let client = qevranta_lightwalletd::Client::connect("http://127.0.0.1:1", None);
    assert!(client.is_ok());
}

#[test]
fn pool_type_values_are_stable() {
    assert_eq!(pb::PoolType::Invalid as i32, 0);
    assert_eq!(pb::PoolType::Transparent as i32, 1);
    assert_eq!(pb::PoolType::Sapling as i32, 2);
    assert_eq!(pb::PoolType::Orchard as i32, 3);
    assert_eq!(pb::PoolType::Ironwood as i32, 4);
    assert_eq!(pb::PoolType::PqTransparent as i32, 5);
}

#[test]
fn ironwood_and_pq_fields_round_trip() {
    use prost::Message;

    let action = pb::CompactOrchardAction {
        nullifier: vec![0x11; 32],
        cmx: vec![0x22; 32],
        ephemeral_key: vec![0x33; 32],
        ciphertext: vec![0x44; 52],
    };

    let block = pb::CompactBlock {
        height: 3_729_082,
        hash: vec![0xab; 32],
        prev_hash: vec![0xcd; 32],
        time: 1_700_000_000,
        header: Vec::new(),
        vtx: vec![pb::CompactTx {
            index: 1,
            txid: vec![0x01; 32],
            fee: 0,
            spends: Vec::new(),
            outputs: Vec::new(),
            actions: Vec::new(),
            ironwood_actions: vec![action.clone()],
            vin: Vec::new(),
            vout: Vec::new(),
            pq_vin: vec![pb::CompactTxIn {
                prevout_txid: vec![0x02; 32],
                prevout_index: 3,
            }],
            pq_vout: vec![pb::CompactPqTxOut {
                value: 12_345,
                format: 0,
                scheme: 1,
                commitment: vec![0x03; 32],
                index: 7,
            }],
        }],
        chain_metadata: Some(pb::ChainMetadata {
            sapling_commitment_tree_size: 0,
            orchard_commitment_tree_size: 1_700_000,
            ironwood_commitment_tree_size: 1_753_558,
        }),
    };

    let bytes = block.encode_to_vec();
    let back = pb::CompactBlock::decode(&bytes[..]).unwrap();

    let tx = &back.vtx[0];
    assert_eq!(tx.ironwood_actions.len(), 1);
    assert_eq!(tx.ironwood_actions[0].ciphertext.len(), 52);
    assert!(tx.actions.is_empty(), "Orchard actions stay separate from Ironwood");
    assert_eq!(tx.pq_vout[0].index, 7);
    assert_eq!(tx.pq_vin[0].prevout_index, 3);
    assert_eq!(
        back.chain_metadata.unwrap().ironwood_commitment_tree_size,
        1_753_558
    );
}

#[test]
fn tree_state_carries_the_ironwood_tree() {
    use prost::Message;

    let ts = pb::TreeState {
        network: "main".into(),
        height: 3_729_082,
        hash: "ab".repeat(32),
        time: 1_700_000_000,
        sapling_tree: String::new(),
        orchard_tree: "00".into(),
        ironwood_tree: "0102".into(),
    };

    let back = pb::TreeState::decode(&ts.encode_to_vec()[..]).unwrap();
    assert_eq!(back.ironwood_tree, "0102");
}

#[test]
fn lightd_info_reports_pq_support() {
    let info = pb::LightdInfo {
        pq_compact_support: true,
        ..Default::default()
    };
    assert!(info.pq_compact_support);
}

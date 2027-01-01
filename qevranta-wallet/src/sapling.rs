//! Sapling: ZIP-32 keys, full-node note scanning, witnesses, and Groth16 parameters.
//!
//! Scanning reads whole blocks from the scan's [`crate::chain::ChainSource`]: the node
//! (`getblock <h> 0`) or a lightwalletd indexer, so there is no
//! light-wallet server and the source never learns which outputs are the wallet's: every
//! block from the wallet's birthday is downloaded, and trial decryption happens here.
//! For every Sapling output in chain order the note commitment is appended to the
//! wallet's copy of the Sapling commitment tree and to every witness the wallet holds;
//! outputs that decrypt with the wallet's external or internal IVK become notes with a
//! fresh witness. Spends are recognized by nullifier.
//!
//! Blocks are fetched in batches by a prefetch thread while the previous batch is
//! decrypted. Each block's hash is computed from its header (SHA256d of the full header,
//! spec "Block ID") and its previous-block hash must match the block before it, so no
//! `getblockhash` call is needed per block.
//!
//! Reorgs: the state after each of the last `REORG_DEPTH + 1` blocks below the node's tip
//! is kept, with the block hash. If the node's hash at the scanned height differs, the
//! wallet rewinds to the newest checkpoint still on the node's chain (zecnerod refuses
//! reorgs deeper than 20 blocks, spec "Reorg limit"). Blocks deeper than that are final,
//! so a catch-up scan keeps no state for them.

use std::collections::{BTreeMap, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use incrementalmerkletree::frontier::CommitmentTree;
use incrementalmerkletree::witness::IncrementalWitness;
use sapling::keys::{FullViewingKey, OutgoingViewingKey, PreparedIncomingViewingKey};
use sapling::note_encryption::{
    try_sapling_note_decryption, try_sapling_output_recovery, Zip212Enforcement,
};
use sapling::zip32::{DiversifiableFullViewingKey, ExtendedSpendingKey};
use sapling::{Node, Note, PaymentAddress, Rseed};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zcash_primitives::merkle_tree::{
    read_commitment_tree, read_incremental_witness, write_commitment_tree,
    write_incremental_witness,
};
use zcash_primitives::transaction::Transaction;
use zcash_protocol::consensus::{BranchId, NetworkConstants};
use zip32::{AccountId, ChildIndex, Scope};

use crate::chain::{ChainBlock, ChainSource};
use crate::error::{Result, WalletError};
use crate::orchard_pool::{OrchardNoteRec, OrchardTree, OrchardWitness};
use crate::params::{Network, ZcashCoin, ZcashParams};
use crate::viewkey::ViewingKeys;
use orchard::tree::MerkleHashOrchard;

pub const REORG_DEPTH: u32 = 20;

/// Scan progress readable from another thread while `sync`/`rescan` runs (API v2.2).
#[derive(Debug, Default)]
pub struct ScanProgress {
    pub scanned: std::sync::atomic::AtomicU32,
    pub target: std::sync::atomic::AtomicU32,
}
pub type Tree = CommitmentTree<Node, 32>;
pub type Witness = IncrementalWitness<Node, 32>;

// ----------------------------------------------------------------------------- keys

pub struct SaplingKeys {
    pub xsk: ExtendedSpendingKey,
    pub xsk_internal: ExtendedSpendingKey,
    pub dfvk: DiversifiableFullViewingKey,
}

impl SaplingKeys {
    /// ZIP-32 `m_Sapling/32'/coin_type'/0'`.
    pub fn from_seed(coin: ZcashCoin, network: Network, seed: &[u8]) -> SaplingKeys {
        let coin = ZcashParams::new(coin, network).coin_type();
        let master = ExtendedSpendingKey::master(seed)
            .expect("ZIP-32 master key derivation from a seed cannot fail");
        // sapling-crypto 0.9 returns Option: derivation of a hardened ZIP-32 path cannot
        // fail, so this is infallible by construction; the expect is a fail-loud guard.
        let xsk = ExtendedSpendingKey::from_path(
            &master,
            &[
                ChildIndex::hardened(32),
                ChildIndex::hardened(coin),
                ChildIndex::hardened(u32::from(AccountId::ZERO)),
            ],
        )
        .expect("hardened ZIP-32 path derivation cannot fail");
        let xsk_internal = xsk
            .derive_internal()
            .expect("internal key derivation from a derived key cannot fail");
        let dfvk = xsk.to_diversifiable_full_viewing_key();
        SaplingKeys {
            xsk,
            xsk_internal,
            dfvk,
        }
    }

    pub fn fvk(&self, scope: Scope) -> FullViewingKey {
        match scope {
            Scope::External => self.dfvk.fvk().clone(),
            Scope::Internal => self.dfvk.to_internal_fvk(),
        }
    }

    pub fn ivks(&self) -> [(Scope, PreparedIncomingViewingKey); 2] {
        [
            (
                Scope::External,
                PreparedIncomingViewingKey::new(&self.dfvk.to_ivk(Scope::External)),
            ),
            (
                Scope::Internal,
                PreparedIncomingViewingKey::new(&self.dfvk.to_ivk(Scope::Internal)),
            ),
        ]
    }

    pub fn ovk(&self, scope: Scope) -> OutgoingViewingKey {
        self.dfvk.to_ovk(scope)
    }

    /// The external address at the first valid diversifier index >= `j`.
    pub fn address_from(&self, j: u128) -> Result<(u128, PaymentAddress)> {
        let idx = zip32::DiversifierIndex::try_from(j)
            .map_err(|_| WalletError::Internal("diversifier index".into()))?;
        let (i, a) = self
            .dfvk
            .find_address(idx)
            .ok_or_else(|| WalletError::Internal("no diversifier found".into()))?;
        Ok((u128::from(i), a))
    }

    pub fn change_address(&self) -> PaymentAddress {
        self.dfvk.change_address().1
    }
}

pub fn encode_address(coin: ZcashCoin, network: Network, a: &PaymentAddress) -> String {
    // The coin's HRP (ZMR: ns / ntestsapling / nregtestsapling; ZEC: zs /
    // ztestsapling) from ZcashParams, the twin of `decode_address`; the string
    // format (Bech32, 43-byte data) is unchanged from Zcash's.
    let hrp = bech32::Hrp::parse(ZcashParams::new(coin, network).hrp_sapling_payment_address())
        .expect("a valid HRP");
    bech32::encode::<bech32::Bech32>(hrp, &a.to_bytes()).expect("encoding is short enough")
}

/// Parses a Sapling payment address for `network` (HRP from the vendored constants:
/// `ntestsapling` on Testnet, `nregtestsapling` on Regtest).
pub fn decode_address(coin: ZcashCoin, network: Network, s: &str) -> Option<PaymentAddress> {
    let data = s.trim();
    let hrp = ZcashParams::new(coin, network).hrp_sapling_payment_address();
    let (h, bytes) = bech32::decode(data).ok()?;
    if h.as_str() != hrp || bytes.len() != 43 {
        return None;
    }
    let arr: [u8; 43] = bytes.try_into().ok()?;
    PaymentAddress::from_bytes(&arr)
}

// ----------------------------------------------------------------------------- state

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct NoteRec {
    pub txid: String,
    pub output_index: u32,
    pub height: u32,
    pub value: u64,
    pub internal: bool,
    /// `PaymentAddress::to_bytes`, hex.
    pub recipient: String,
    /// 1 byte (ZIP-212 flag: 2 = AfterZip212) + 32 bytes rseed, hex.
    pub rseed: String,
    pub nullifier: String,
    pub memo: String,
    /// Serialized incremental witness, hex.
    pub witness: String,
    pub spent_in: Option<String>,
    pub spent_height: Option<u32>,
}

impl NoteRec {
    pub fn note(&self) -> Result<Note> {
        let rb = hex::decode(&self.recipient).map_err(|_| corrupt("recipient"))?;
        let ra: [u8; 43] = rb.try_into().map_err(|_| corrupt("recipient"))?;
        let recipient = PaymentAddress::from_bytes(&ra).ok_or_else(|| corrupt("recipient"))?;
        let rs = hex::decode(&self.rseed).map_err(|_| corrupt("rseed"))?;
        if rs.len() != 33 {
            return Err(corrupt("rseed"));
        }
        let mut r = [0u8; 32];
        r.copy_from_slice(&rs[1..]);
        let rseed = match rs[0] {
            2 => Rseed::AfterZip212(r),
            1 => Rseed::BeforeZip212(
                Option::from(jubjub::Fr::from_bytes(&r)).ok_or_else(|| corrupt("rseed"))?,
            ),
            _ => return Err(corrupt("rseed")),
        };
        Ok(Note::from_parts(
            recipient,
            sapling::value::NoteValue::from_raw(self.value),
            rseed,
        ))
    }

    pub fn witness(&self) -> Result<Witness> {
        let b = hex::decode(&self.witness).map_err(|_| corrupt("witness"))?;
        read_incremental_witness::<Node, _, 32>(&b[..]).map_err(|_| corrupt("witness"))
    }
}

fn corrupt(what: &str) -> WalletError {
    WalletError::CorruptWalletFile(format!("sapling note {what}"))
}

fn rseed_hex(r: &Rseed) -> String {
    let mut v = Vec::with_capacity(33);
    match r {
        Rseed::AfterZip212(b) => {
            v.push(2);
            v.extend_from_slice(b);
        }
        Rseed::BeforeZip212(fr) => {
            v.push(1);
            v.extend_from_slice(&fr.to_bytes());
        }
    }
    hex::encode(v)
}

pub(crate) fn tree_hex(t: &Tree) -> String {
    let mut v = vec![];
    write_commitment_tree(t, &mut v).expect("writing to a Vec cannot fail");
    hex::encode(v)
}

pub(crate) fn tree_from_hex(s: &str) -> Result<Tree> {
    let b = hex::decode(s).map_err(|_| corrupt("tree"))?;
    read_commitment_tree::<Node, _, 32>(&b[..]).map_err(|_| corrupt("tree"))
}

fn witness_hex(w: &Witness) -> String {
    let mut v = vec![];
    write_incremental_witness(w, &mut v).expect("writing to a Vec cannot fail");
    hex::encode(v)
}

/// The scan cursor: everything the wallet knows after block `height`, for both shielded
/// pools, so a reorg rewinds Sapling and Orchard together.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ScanPoint {
    pub height: u32,
    pub block_hash: String,
    pub tree: String,
    pub notes: Vec<NoteRec>,
    /// Orchard note commitment tree after this block, hex (wallet file v2). Empty in points
    /// written by v0.2.x, which are never scanned from: opening such a file restarts the scan.
    #[serde(default)]
    pub orchard_tree: String,
    #[serde(default)]
    pub orchard_notes: Vec<OrchardNoteRec>,
    /// Ironwood (NU6.3) note commitment tree after this block, hex. A separate
    /// pool with its own tree: it is never the Orchard tree. Absent in files
    /// written before Ironwood support, which have no Ironwood notes.
    #[serde(default)]
    pub ironwood_tree: String,
    #[serde(default)]
    pub ironwood_notes: Vec<OrchardNoteRec>,
    /// None in checkpoints made without PQ tracking (including older files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pq_coins: Option<Vec<PqCoin>>,
    /// False in checkpoints written before confirmed PQ activity was recorded.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) pq_history: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub(crate) struct PqCoin {
    pub(crate) outpoint: crate::compact::PqOutPoint,
    pub(crate) value: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SaplingState {
    pub birthday: u32,
    pub next_diversifier: u128,
    /// Diversifier index of the most recently handed-out address (None: the default one).
    #[serde(default)]
    pub current_diversifier: Option<u128>,
    /// None until the first scan.
    pub tip: Option<ScanPoint>,
    /// States after the previous blocks, newest last, at most REORG_DEPTH + 1.
    pub history: VecDeque<ScanPoint>,
    /// Transactions that received or spent this wallet's notes, by txid (for history
    /// without asking the node about them).
    #[serde(default)]
    pub txs: BTreeMap<String, TxInfo>,
    /// Hash of every block in which the scan found a note of this wallet, by height (API
    /// v4.2): the exchange cursors name the block a deposit is in. Rewound with the scan.
    #[serde(default)]
    pub note_blocks: BTreeMap<u32, String>,
}

impl SaplingState {
    pub fn new(birthday: u32) -> SaplingState {
        SaplingState {
            birthday: birthday.max(1),
            next_diversifier: 0,
            current_diversifier: None,
            tip: None,
            history: VecDeque::new(),
            txs: BTreeMap::new(),
            note_blocks: BTreeMap::new(),
        }
    }

    pub fn notes(&self) -> &[NoteRec] {
        self.tip.as_ref().map(|t| &t.notes[..]).unwrap_or(&[])
    }

    pub fn orchard_notes(&self) -> &[OrchardNoteRec] {
        self.tip
            .as_ref()
            .map(|t| &t.orchard_notes[..])
            .unwrap_or(&[])
    }

    /// Orchard anchor (tree root) at the scanned tip.
    pub fn orchard_anchor(&self) -> Result<orchard::Anchor> {
        let t = self
            .tip
            .as_ref()
            .ok_or_else(|| WalletError::Internal("not scanned".into()))?;
        Ok(orchard::Anchor::from(
            crate::orchard_pool::tree_from_hex(&t.orchard_tree)?.root(),
        ))
    }

    pub fn ironwood_notes(&self) -> &[OrchardNoteRec] {
        self.tip
            .as_ref()
            .map(|t| &t.ironwood_notes[..])
            .unwrap_or(&[])
    }

    /// Ironwood anchor (root of the Ironwood pool's own tree) at the scanned
    /// tip. An empty Ironwood tree before Nu6.3, which is the empty-tree anchor
    /// and matches an empty pool — a builder only uses it when Ironwood is
    /// active at the target height.
    pub fn ironwood_anchor(&self) -> Result<orchard::Anchor> {
        let t = self
            .tip
            .as_ref()
            .ok_or_else(|| WalletError::Internal("not scanned".into()))?;
        let tree = if t.ironwood_tree.is_empty() {
            crate::orchard_pool::IronwoodTree::empty()
        } else {
            crate::orchard_pool::ironwood_tree_from_hex(&t.ironwood_tree)?
        };
        Ok(orchard::Anchor::from(tree.root()))
    }

    pub fn scanned_height(&self) -> Option<u32> {
        self.tip.as_ref().map(|t| t.height)
    }

    /// Anchor (tree root) at the scanned tip.
    pub fn anchor(&self) -> Result<sapling::Anchor> {
        let t = self
            .tip
            .as_ref()
            .ok_or_else(|| WalletError::Internal("not scanned".into()))?;
        Ok(sapling::Anchor::from(tree_from_hex(&t.tree)?.root()))
    }
}

/// A transaction as the wallet's history needs it. Built from the raw transaction, so a
/// scanned block and a `getrawtransaction` answer give the same record.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct TxInfo {
    pub txid: String,
    /// None while unmined.
    pub height: Option<u32>,
    /// Block time, unix seconds.
    pub time: Option<i64>,
    pub coinbase: bool,
    /// Transparent inputs as (previous txid, output index).
    pub inputs: Vec<(String, u32)>,
    /// Transparent outputs by index: value and address (P2PKH/P2SH only).
    pub outputs: Vec<(u64, Option<String>)>,
    pub sapling_spends: u32,
    /// Sapling value balance (positive: value leaving the Sapling pool).
    pub sapling_value_balance: i64,
    /// Sapling and Orchard outputs to others, recovered with the wallet's outgoing viewing keys.
    pub sent_to: Vec<(String, u64)>,
    /// Orchard actions (each may hold a real or a dummy spend). Wallet file v2.
    #[serde(default)]
    pub orchard_actions: u32,
    /// Orchard value balance (positive: value leaving the Orchard pool). Wallet file v2.
    #[serde(default)]
    pub orchard_value_balance: i64,
    /// Ironwood value balance (positive: value leaving the Ironwood pool). NU6.3.
    #[serde(default)]
    pub ironwood_value_balance: i64,
    /// Seen through a lightwalletd compact block: the shielded value balances are not in a
    /// compact block, so this transaction's fee is unknown (`None`), not zero.
    #[serde(default)]
    pub compact: bool,
    /// PQ effects attributed by the scanner. Raw transaction records only supply the fee.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq: Option<PqActivity>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct PqActivity {
    pub(crate) received: u64,
    pub(crate) spent: u64,
    pub(crate) fee: Option<u64>,
}

impl PqActivity {
    fn involves_wallet(&self) -> bool {
        self.received != 0 || self.spent != 0
    }
}

impl TxInfo {
    fn with_pq_activity(mut self, mut activity: PqActivity) -> Self {
        if activity.involves_wallet() {
            activity.fee = self.pq.as_ref().and_then(|pq| pq.fee);
            self.pq = Some(activity);
        }
        self
    }

    /// A transaction seen through a compact block: only what the indexer serves (txid,
    /// height, time). No value balance, no memo, no transparent legs: the wallet keeps it
    /// as history and leaves the fee unknown rather than reporting a wrong one.
    pub(crate) fn compact(txid: String, height: u32, time: u32) -> TxInfo {
        TxInfo {
            txid,
            height: Some(height),
            time: Some(i64::from(time)),
            coinbase: false,
            inputs: vec![],
            outputs: vec![],
            sapling_spends: 0,
            sapling_value_balance: 0,
            sent_to: vec![],
            orchard_actions: 0,
            orchard_value_balance: 0,
            ironwood_value_balance: 0,
            compact: true,
            pq: None,
        }
    }
}

/// The transparent address a standard output script pays, if it is P2PKH or P2SH.
pub fn script_address(coin: ZcashCoin, network: Network, script: &[u8]) -> Option<String> {
    let p = ZcashParams::new(coin, network);
    let (prefix, hash) = match script {
        [0x76, 0xa9, 0x14, h @ .., 0x88, 0xac] if h.len() == 20 => {
            (p.b58_pubkey_address_prefix(), h)
        }
        [0xa9, 0x14, h @ .., 0x87] if h.len() == 20 => (p.b58_script_address_prefix(), h),
        _ => return None,
    };
    let mut v = prefix.to_vec();
    v.extend_from_slice(hash);
    Some(bs58::encode(v).with_check().into_string())
}

/// Builds the history record of `tx`. `dfvk` and `ofvk` recover the recipients of our own
/// shielded sends (outputs to our own addresses are left out).
pub fn tx_info(
    coin: ZcashCoin,
    network: Network,
    tx: &Transaction,
    height: Option<u32>,
    time: Option<i64>,
    dfvk: &DiversifiableFullViewingKey,
    ofvk: &orchard::keys::FullViewingKey,
) -> TxInfo {
    tx_info_view(
        coin,
        network,
        tx,
        height,
        time,
        &ViewingKeys::full(dfvk.clone(), ofvk.clone()),
    )
}

/// As [`tx_info`], with whatever viewing keys the wallet has (API v4.2): outgoing payments
/// are recovered only with full viewing keys.
pub fn tx_info_view(
    coin: ZcashCoin,
    network: Network,
    tx: &Transaction,
    height: Option<u32>,
    time: Option<i64>,
    keys: &ViewingKeys,
) -> TxInfo {
    let (mut inputs, mut outputs, mut coinbase) = (vec![], vec![], tx.coinbase_bundle().is_some());
    let mut pq = None;
    if let Some(b) = tx.transparent_bundle() {
        if !b.pq_inputs().is_empty() || !b.pq_outputs().is_empty() {
            pq = Some(PqActivity { fee: tx.fee_amount().map(u64::from), ..Default::default() });
        }
        // zcash_transparent 0.13 moved `is_coinbase()` out; the definition is
        // the one zcashd uses: exactly one input whose prevout is null.
        coinbase |= matches!(b.vin(), [i] if *i.prevout() == zcash_transparent::bundle::OutPoint::NULL);
        if !coinbase {
            for i in b.vin() {
                let mut h = *i.prevout().hash();
                h.reverse();
                inputs.push((hex::encode(h), i.prevout().n()));
            }
        }
        for o in b.vout() {
            outputs.push((
                o.value().into_u64(),
                script_address(coin, network, &o.script_pubkey().0 .0),
            ));
        }
    }
    let (mut sapling_spends, mut sapling_value_balance, mut sent_to) = (0, 0, vec![]);
    if let Some(b) = tx.sapling_bundle() {
        sapling_spends = b.shielded_spends().len() as u32;
        sapling_value_balance = i64::from(*b.value_balance());
        if let Some(ovk) = keys.sapling_ovk(Scope::External) {
            for (addr, v, _) in recover_outputs(tx, &ovk).into_iter().flatten() {
                if v == 0 || keys.sapling_index_of(&addr).is_some() {
                    continue;
                }
                sent_to.push((encode_address(coin, network, &addr), v));
            }
        }
    }
    let (mut orchard_actions, mut orchard_value_balance) = (0, 0);
    if let Some(b) = tx.orchard_bundle() {
        orchard_actions = b.actions().len() as u32;
        orchard_value_balance = i64::from(*b.value_balance());
        let ovks = keys.orchard_ovks();
        for (addr, v, _) in crate::orchard_pool::recover_outputs(b, &ovks)
            .into_iter()
            .flatten()
        {
            if v == 0 || keys.orchard_index_of(&addr).is_some() {
                continue;
            }
            // Skipped when it cannot be encoded: no hex is ever shown as an address.
            if let Ok(s) = crate::orchard_pool::encode_orchard_only(coin, network, &addr) {
                sent_to.push((s, v));
            }
        }
    }
    // Ironwood is a second Orchard-protocol pool: its own value balance, and its outputs are
    // encrypted the same way (the recovery uses the same Orchard outgoing viewing keys).
    let mut ironwood_value_balance = 0;
    if let Some(b) = tx.ironwood_bundle() {
        ironwood_value_balance = i64::from(*b.value_balance());
        let ovks = keys.orchard_ovks();
        for (addr, v, _) in crate::orchard_pool::recover_outputs(b, &ovks)
            .into_iter()
            .flatten()
        {
            if v == 0 || keys.orchard_index_of(&addr).is_some() {
                continue;
            }
            if let Ok(s) = crate::orchard_pool::encode_orchard_only(coin, network, &addr) {
                sent_to.push((s, v));
            }
        }
    }
    TxInfo {
        txid: tx.txid().to_string(),
        height,
        time,
        coinbase,
        inputs,
        outputs,
        sapling_spends,
        sapling_value_balance,
        sent_to,
        orchard_actions,
        orchard_value_balance,
        ironwood_value_balance,
        compact: false,
        pq,
    }
}

/// Outcome of a scan.
#[derive(Debug, Default)]
pub struct ScanReport {
    pub scanned_to: u32,
    pub rewound_from: Option<u32>,
    pub new_notes: u32,
    /// The scan reached the tip it was given.
    pub done: bool,
}

/// What the wallet reads from a block header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockHeader {
    /// Display (byte-reversed) hex, as zecnerod prints it.
    pub hash: String,
    pub prev_hash: String,
    pub time: u32,
}

/// As [`parse_block`], parsing each transaction under the consensus branch that is in
/// force for this coin, network and block height (`crate::params::branch_id_for`).
///
/// The branch is not needed to split a v5/v6 transaction into its bundles (the wire
/// format is fixed), but `zcash_primitives` derives each bundle's *version* from it:
/// under `BranchId::ZmrGenesis` an Ironwood bundle has no bundle version
/// (`bundle_version_for_branch` returns `None`), so a ZEC v6 transaction with an
/// Ironwood bundle fails to convert. The scan must therefore pass the block's own branch.
pub fn parse_block_at(
    raw: &[u8],
    coin: ZcashCoin,
    network: Network,
    height: u32,
) -> Result<(BlockHeader, Vec<Transaction>)> {
    let mut r = raw;
    let mut hdr = [0u8; 140];
    r.read_exact(&mut hdr)
        .map_err(|_| WalletError::Internal("short block".into()))?;
    let sol = read_compact(&mut r)?;
    if sol > r.len() as u64 {
        return Err(WalletError::Internal("short block".into()));
    }
    let mut skip = vec![0u8; sol as usize];
    r.read_exact(&mut skip)
        .map_err(|_| WalletError::Internal("short block".into()))?;
    let header_len = raw.len() - r.len();
    let mut hash: [u8; 32] = Sha256::digest(Sha256::digest(&raw[..header_len])).into();
    hash.reverse();
    let mut prev = [0u8; 32];
    prev.copy_from_slice(&hdr[4..36]);
    prev.reverse();
    let time = u32::from_le_bytes(hdr[100..104].try_into().expect("4 bytes"));
    let n = read_compact(&mut r)?;
    let branch = crate::params::branch_id_for(coin, network, height);
    let mut txs = Vec::with_capacity(n.min(10_000) as usize);
    for _ in 0..n {
        txs.push(
            Transaction::read(&mut r, branch)
                .map_err(|e| WalletError::Internal(format!("tx parse: {e}")))?,
        );
    }
    if !r.is_empty() {
        return Err(WalletError::Internal("trailing bytes in block".into()));
    }
    Ok((
        BlockHeader {
            hash: hex::encode(hash),
            prev_hash: hex::encode(prev),
            time,
        },
        txs,
    ))
}

/// Minimal block parser: 140-byte header, the Equihash solution field (empty in
/// Zecnero: a single 0x00 compact size, spec "Header"), then the transactions. The block
/// hash is SHA256d of the header including the solution field (spec "Block ID").
///
/// Kept for callers with no height to hand: it parses under `BranchId::ZmrGenesis`, which
/// is right for ZMR v5 transactions. Anything that knows the block height should use
/// [`parse_block_at`], which is what the scan does.
pub fn parse_block(raw: &[u8]) -> Result<(BlockHeader, Vec<Transaction>)> {
    let mut r = raw;
    let mut hdr = [0u8; 140];
    r.read_exact(&mut hdr)
        .map_err(|_| WalletError::Internal("short block".into()))?;
    let sol = read_compact(&mut r)?;
    if sol > r.len() as u64 {
        return Err(WalletError::Internal("short block".into()));
    }
    let mut skip = vec![0u8; sol as usize];
    r.read_exact(&mut skip)
        .map_err(|_| WalletError::Internal("short block".into()))?;
    let header_len = raw.len() - r.len();
    let mut hash: [u8; 32] = Sha256::digest(Sha256::digest(&raw[..header_len])).into();
    hash.reverse();
    let mut prev = [0u8; 32];
    prev.copy_from_slice(&hdr[4..36]);
    prev.reverse();
    let time = u32::from_le_bytes(hdr[100..104].try_into().expect("4 bytes"));
    let n = read_compact(&mut r)?;
    let mut txs = Vec::with_capacity(n.min(10_000) as usize);
    for _ in 0..n {
        txs.push(
            Transaction::read(&mut r, BranchId::ZmrGenesis)
                .map_err(|e| WalletError::Internal(format!("tx parse: {e}")))?,
        );
    }
    if !r.is_empty() {
        return Err(WalletError::Internal("trailing bytes in block".into()));
    }
    Ok((
        BlockHeader {
            hash: hex::encode(hash),
            prev_hash: hex::encode(prev),
            time,
        },
        txs,
    ))
}

/// The transactions of a raw block.
pub fn parse_block_txs(raw: &[u8]) -> Result<Vec<Transaction>> {
    parse_block(raw).map(|(_, t)| t)
}

fn read_compact(r: &mut &[u8]) -> Result<u64> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)
        .map_err(|_| WalletError::Internal("short block".into()))?;
    Ok(match b[0] {
        0xfd => {
            let mut x = [0u8; 2];
            r.read_exact(&mut x)
                .map_err(|_| WalletError::Internal("short block".into()))?;
            u16::from_le_bytes(x) as u64
        }
        0xfe => {
            let mut x = [0u8; 4];
            r.read_exact(&mut x)
                .map_err(|_| WalletError::Internal("short block".into()))?;
            u32::from_le_bytes(x) as u64
        }
        0xff => {
            let mut x = [0u8; 8];
            r.read_exact(&mut x)
                .map_err(|_| WalletError::Internal("short block".into()))?;
            u64::from_le_bytes(x)
        }
        v => v as u64,
    })
}

/// Initial tree state before block `birthday`: `birthday.max(1) - 1` from the source.
fn initial_point(source: &dyn ChainSource, birthday: u32) -> Result<ScanPoint> {
    // A birthday of 0 comes only from a damaged wallet file; start at block 1 as `new` does.
    let h = birthday.max(1) - 1;
    let ts = source.tree_state(h)?;
    // A source that grabbed another height's state would seed every tree wrong.
    if ts.height != h {
        return Err(WalletError::Internal(format!(
            "tree state for block {} asked at {h}",
            ts.height
        )));
    }
    Ok(ScanPoint {
        height: h,
        block_hash: ts.hash.unwrap_or_default(),
        tree: ts.sapling,
        notes: vec![],
        orchard_tree: ts.orchard,
        orchard_notes: vec![],
        ironwood_tree: ts.ironwood,
        ironwood_notes: vec![],
        pq_coins: None,
        pq_history: false,
    })
}

/// Brings `state` up to `tip`, handling reorgs up to REORG_DEPTH. With a `budget` the scan
/// stops after about that long (`done` is then false) with `state` consistent at the last
/// block scanned, so the caller can save and continue. On an error `state` is also left
/// consistent at the last block scanned.
#[allow(clippy::too_many_arguments)]
pub fn scan(
    state: &mut SaplingState,
    coin: ZcashCoin,
    network: Network,
    dfvk: &DiversifiableFullViewingKey,
    ofvk: &orchard::keys::FullViewingKey,
    source: &dyn ChainSource,
    tip: u32,
    progress: &ScanProgress,
    budget: Option<Duration>,
) -> Result<ScanReport> {
    scan_view(
        state,
        coin,
        network,
        &ViewingKeys::full(dfvk.clone(), ofvk.clone()),
        source,
        tip,
        progress,
        budget,
    )
}

/// As [`scan`], with whatever viewing keys the wallet has (API v4.2). With incoming viewing
/// keys only the external scope is decrypted and no nullifier is known, so spends are not
/// seen (the notes' `nullifier` is empty).
///
/// The blocks come from `source` ([`crate::chain::FullNodeSource`] for the node, the
/// lightwalletd source); everything the scan checks against is built from
/// them and from the wallet's own state.
#[allow(clippy::too_many_arguments)]
pub fn scan_view(
    state: &mut SaplingState,
    coin: ZcashCoin,
    network: Network,
    keys: &ViewingKeys,
    source: &dyn ChainSource,
    tip: u32,
    progress: &ScanProgress,
    budget: Option<Duration>,
) -> Result<ScanReport> {
    use std::sync::atomic::Ordering::Relaxed;
    let started = Instant::now();
    progress.target.store(tip, Relaxed);
    let mut report = ScanReport::default();
    if state.birthday > tip + 1 {
        return Err(WalletError::NotSynced(format!(
            "the node is at block {tip}, before this wallet's first block {}",
            state.birthday
        )));
    }
    // A node further behind than any reorg can reach is lagging (still syncing, or cut
    // off from its peers), not on another chain: keep our state and wait for it.
    let scanned = state.tip.as_ref().map(|t| t.height).unwrap_or(0);
    if scanned > tip + REORG_DEPTH {
        return Err(WalletError::NotSynced(format!(
            "the node is at block {tip}, more than {REORG_DEPTH} blocks behind this wallet (block {scanned})"
        )));
    }
    let watch_pq = coin == ZcashCoin::Zcash && keys.pq_receivers.is_some();
    if watch_pq && crate::params::pq_active(coin, network, tip) && !source.includes_pq() {
        return Err(WalletError::Internal("the block source does not supply PQ transparent effects".into()));
    }
    // Older checkpoints may have skipped PQ payments or tracked only the unspent set.
    // Replay from the birthday so spent outputs can be attributed to confirmed activity.
    let needs_pq_replay = watch_pq && state.tip.as_ref().is_some_and(|p| {
        p.height >= state.birthday && (p.pq_coins.is_none() || !p.pq_history)
            && crate::params::pq_active(coin, network, p.height)
    });
    if state.tip.is_none() || needs_pq_replay {
        let point = initial_point(source, state.birthday)?;
        if needs_pq_replay {
            state.history.clear();
            state.txs.clear();
            state.note_blocks.clear();
        }
        state.tip = Some(point);
    }
    // Reorg check: walk back until our recorded block is on the source's chain. The node
    // answers per height (`getblockhash`); lightwalletd has no per-height lookup, so a
    // source without one is checked through the next block's prevHash (`chain::links_to`).
    loop {
        let cur = state.tip.as_ref().expect("set");
        if cur.height > tip || !crate::chain::links_to(source, cur.height, &cur.block_hash, tip)? {
            let from = cur.height;
            match state.history.pop_back() {
                Some(prev) => {
                    report.rewound_from.get_or_insert(from);
                    let h = prev.height;
                    state.txs.retain(|_, t| t.height.is_none_or(|x| x <= h));
                    state.note_blocks.retain(|x, _| *x <= h);
                    state.tip = Some(prev);
                }
                None => {
                    return Err(WalletError::Internal(format!(
                        "chain reorganized deeper than {REORG_DEPTH} blocks below height {from}; rescan from the birthday"
                    )))
                }
            }
        } else {
            break;
        }
    }

    let cur = state.tip.clone().expect("set");
    if cur.orchard_tree.is_empty() {
        // A v0.2.x checkpoint: the file is migrated by restarting the scan when it is opened.
        return Err(WalletError::Internal(
            "the scan state has no Orchard tree; rescan from the birthday".into(),
        ));
    }
    if cur.ironwood_tree.is_empty()
        && cur.height >= crate::params::CoinPolicy::new(coin, network).ironwood_from_height().unwrap_or(u32::MAX)
    {
        // A checkpoint written before Ironwood support, or by the old `initial_point`
        // that seeded this tree empty and not from the node: the tree is missing every
        // Ironwood commitment up to `cur.height`, so every root it would give is wrong.
        // Restart from the birthday, as for the missing-Orchard-tree case.
        return Err(WalletError::Internal(
            "the scan state has no Ironwood tree past NU6.3; rescan from the birthday".into(),
        ));
    }
    progress.scanned.store(cur.height, Relaxed);
    let start = cur.height + 1;
    if start > tip {
        report.scanned_to = cur.height;
        report.done = true;
        return Ok(report);
    }
    let ivks = keys.sapling_ivks();
    let nks = [
        (Scope::External, keys.sapling_nk(Scope::External)),
        (Scope::Internal, keys.sapling_nk(Scope::Internal)),
    ];
    // Blocks at or above this height may still be reorganized: keep a checkpoint for each.
    let checkpoint_from = tip.saturating_sub(REORG_DEPTH);

    let oivks = keys.orchard_ivks();
    let mut scan = Scanning {
        tree: tree_from_hex(&cur.tree)?,
        witnesses: cur
            .notes
            .iter()
            .map(|n| {
                if n.spent_in.is_none() {
                    n.witness().map(Some)
                } else {
                    Ok(None)
                }
            })
            .collect::<Result<Vec<_>>>()?,
        notes: cur.notes,
        otree: crate::orchard_pool::tree_from_hex(&cur.orchard_tree)?,
        owitnesses: cur
            .orchard_notes
            .iter()
            .map(|n| {
                if n.spent_in.is_none() {
                    n.witness().map(Some)
                } else {
                    Ok(None)
                }
            })
            .collect::<Result<Vec<_>>>()?,
        onotes: cur.orchard_notes,
        itree: if cur.ironwood_tree.is_empty() {
            crate::orchard_pool::IronwoodTree::empty()
        } else {
            crate::orchard_pool::ironwood_tree_from_hex(&cur.ironwood_tree)?
        },
        iwitnesses: cur
            .ironwood_notes
            .iter()
            .map(|n| {
                if n.spent_in.is_none() {
                    n.witness().map(Some)
                } else {
                    Ok(None)
                }
            })
            .collect::<Result<Vec<_>>>()?,
        inotes: cur.ironwood_notes,
        pq_coins: watch_pq.then(|| cur.pq_coins.unwrap_or_default()),
        new_txs: vec![],
        new_blocks: vec![],
        last: (cur.height, cur.block_hash),
        committed: cur.height,
    };

    let stop = AtomicBool::new(false);
    let batch = source.batch_hint().max(1);
    let outcome: Result<()> = std::thread::scope(|s| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Result<ChainBlock>>(3);
        let stop = &stop;
        s.spawn(move || {
            let mut h = start;
            while h <= tip && !stop.load(Ordering::Relaxed) {
                let end = h.saturating_add(batch - 1).min(tip);
                let blocks = match source.block_range(h, end) {
                    Ok(b) => b,
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return;
                    }
                };
                // The source may return fewer blocks than asked (a stream that ended
                // early) or the wrong heights. A gap must not be scanned over: the next
                // scan would then believe it is at a height it never read.
                let mut want = h;
                for b in blocks {
                    let out = match b {
                        Ok(b) if b.height == want => {
                            want += 1;
                            Ok(b)
                        }
                        Ok(b) => Err(WalletError::Internal(format!(
                            "the block source returned block {} where {want} was asked",
                            b.height
                        ))),
                        Err(e) => Err(e),
                    };
                    let failed = out.is_err();
                    if tx.send(out).is_err() || failed {
                        return;
                    }
                    // The scan stopped (budget, or a broken link): stop fetching too.
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                }
                if want != end + 1 {
                    let _ = tx.send(Err(WalletError::Internal(format!(
                        "the block source stopped at block {} of {end}",
                        want - 1
                    ))));
                    return;
                }
                h = end + 1;
            }
        });
        let result = (|| {
            for b in rx.iter() {
                let b = match b {
                    Ok(b) => b,
                    Err(e @ (WalletError::NodeUnreachable(_) | WalletError::NodeBusy(_))) => {
                        // The fetch failed before applying another block. Keep the
                        // complete prefix so the next round starts at the missing block.
                        if scan.committed != scan.last.0 {
                            scan.commit(state);
                        }
                        return Err(e);
                    }
                    Err(e) => return Err(e),
                };
                let (h, hdr) = (b.height, b.header);
                if hdr.prev_hash != scan.last.1 {
                    // The source's chain changed under us; the next scan rewinds.
                    return Ok(());
                }
                match b.body {
                    crate::chain::BlockBody::Full(txs) => scan.block(
                        coin,
                        network,
                        keys,
                        &ivks,
                        &nks,
                        &oivks,
                        h,
                        &hdr,
                        &txs,
                        &mut report,
                    )?,
                    crate::chain::BlockBody::Compact(cb) => scan.compact_block(
                        keys, &ivks, &oivks, &hdr, &cb,
                        crate::params::pq_active(coin, network, h), &mut report,
                    )?,
                }
                progress.scanned.store(h, Relaxed);
                if h >= checkpoint_from {
                    scan.commit(state);
                }
                if h < tip && budget.is_some_and(|b| started.elapsed() >= b) {
                    return Ok(());
                }
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        drop(rx);
        result
    });
    // A block that failed part-way left the tree with appends the state does not name:
    // commit only after a clean run.
    if outcome.is_ok() && scan.committed != scan.last.0 {
        scan.commit(state);
    }
    report.scanned_to = scan.committed;
    report.done = scan.committed == tip;
    outcome.map(|_| report)
}

/// Scan state between checkpoints.
struct Scanning {
    tree: Tree,
    notes: Vec<NoteRec>,
    witnesses: Vec<Option<Witness>>,
    otree: OrchardTree,
    onotes: Vec<OrchardNoteRec>,
    owitnesses: Vec<Option<OrchardWitness>>,
    /// Ironwood pool (NU6.3): its own tree, notes and witnesses.
    itree: crate::orchard_pool::IronwoodTree,
    inotes: Vec<OrchardNoteRec>,
    iwitnesses: Vec<Option<crate::orchard_pool::IronwoodWitness>>,
    pq_coins: Option<Vec<PqCoin>>,
    new_txs: Vec<TxInfo>,
    /// (height, hash) of blocks that brought new notes since the last commit.
    new_blocks: Vec<(u32, String)>,
    /// Height and hash of the last block processed.
    last: (u32, String),
    /// Height of the last block written into the state.
    committed: u32,
}

/// Apply spends before receives, in block transaction order. Only the full shared
/// outpoint identifies a PQ coin; the index alone cannot distinguish coin kinds.
fn apply_pq(
    coins: &mut Vec<PqCoin>,
    receivers: &zcash_address::unified::PqP2shReceivers,
    txid: [u8; 32],
    inputs: impl Iterator<Item = crate::compact::PqOutPoint>,
    outputs: impl Iterator<Item = crate::compact::PqOutput>,
) -> Result<PqActivity> {
    let mut activity = PqActivity::default();
    for input in inputs {
        if let Some(i) = coins.iter().position(|c| c.outpoint == input) {
            activity.spent = crate::tx::sum_zat([activity.spent, coins.swap_remove(i).value])?;
        }
    }
    for output in outputs {
        if (output.format, output.scheme) != (0, 1) {
            continue;
        }
        let mut receiver = [0; 33];
        receiver[0] = output.scheme;
        receiver[1..].copy_from_slice(&output.commitment);
        if receivers.as_bytes().chunks_exact(33).any(|r| r == receiver) {
            let outpoint = crate::compact::PqOutPoint { txid, index: output.index };
            if !coins.iter().any(|c| c.outpoint == outpoint) {
                activity.received = crate::tx::sum_zat([activity.received, output.value])?;
                coins.push(PqCoin { outpoint, value: output.value });
            }
        }
    }
    Ok(activity)
}

impl Scanning {
    #[allow(clippy::too_many_arguments)]
    fn block(
        &mut self,
        coin: ZcashCoin,
        network: Network,
        keys: &ViewingKeys,
        ivks: &[(Scope, PreparedIncomingViewingKey)],
        nks: &[(Scope, Option<sapling::keys::NullifierDerivingKey>); 2],
        oivks: &[(orchard::keys::Scope, orchard::keys::IncomingViewingKey)],
        h: u32,
        hdr: &BlockHeader,
        txs: &[Transaction],
        report: &mut ScanReport,
    ) -> Result<()> {
        let notes_before = report.new_notes;
        let pq_active = crate::params::pq_active(coin, network, h);
        for tx in txs {
            let pq = if pq_active { self.full_pq(keys, tx)? } else { PqActivity::default() };
            let mut ours = pq.involves_wallet();
            let mut txid = None;
            if let Some(bundle) = tx.orchard_bundle() {
                ours |= self.orchard_bundle(tx, bundle, keys, oivks, h, &mut txid, report)?;
            }
            if let Some(bundle) = tx.ironwood_bundle() {
                ours |= self.ironwood_bundle(tx, bundle, keys, oivks, h, &mut txid, report)?;
            }
            let Some(bundle) = tx.sapling_bundle() else {
                if ours {
                    self.new_txs.push(tx_info_view(
                        coin,
                        network,
                        tx,
                        Some(h),
                        Some(i64::from(hdr.time)),
                        keys,
                    ).with_pq_activity(pq));
                }
                continue;
            };
            for sp in bundle.shielded_spends() {
                let nf = hex::encode(sp.nullifier().0);
                for (i, n) in self.notes.iter_mut().enumerate() {
                    if n.nullifier == nf && n.spent_in.is_none() {
                        n.spent_in =
                            Some(txid.get_or_insert_with(|| tx.txid().to_string()).clone());
                        n.spent_height = Some(h);
                        self.witnesses[i] = None;
                        ours = true;
                    }
                }
            }
            for (oi, out) in bundle.shielded_outputs().iter().enumerate() {
                let node = Node::from_cmu(out.cmu());
                self.tree
                    .append(node)
                    .map_err(|_| WalletError::Internal("tree full".into()))?;
                for w in self.witnesses.iter_mut().flatten() {
                    w.append(node)
                        .map_err(|_| WalletError::Internal("witness full".into()))?;
                }
                for (scope, ivk) in ivks {
                    if let Some((note, _addr, memo)) =
                        try_sapling_note_decryption(ivk, out, Zip212Enforcement::On)
                    {
                        let w = Witness::from_tree(self.tree.clone())
                            .ok_or_else(|| WalletError::Internal("witness".into()))?;
                        let pos = u64::from(w.witnessed_position());
                        let nk = &nks.iter().find(|(s, _)| s == scope).expect("both scopes").1;
                        // Without a full viewing key the nullifier is unknown (and spends unseen).
                        let nf = nk
                            .as_ref()
                            .map(|nk| hex::encode(note.nf(nk, pos).0))
                            .unwrap_or_default();
                        self.notes.push(NoteRec {
                            txid: txid.get_or_insert_with(|| tx.txid().to_string()).clone(),
                            output_index: oi as u32,
                            height: h,
                            value: note.value().inner(),
                            internal: *scope == Scope::Internal,
                            recipient: hex::encode(note.recipient().to_bytes()),
                            rseed: rseed_hex(note.rseed()),
                            nullifier: nf,
                            memo: hex::encode(memo),
                            witness: String::new(),
                            spent_in: None,
                            spent_height: None,
                        });
                        self.witnesses.push(Some(w));
                        report.new_notes += 1;
                        ours = true;
                        break;
                    }
                }
            }
            if ours {
                self.new_txs.push(tx_info_view(
                    coin,
                    network,
                    tx,
                    Some(h),
                    Some(i64::from(hdr.time)),
                    keys,
                ).with_pq_activity(pq));
            }
        }
        if report.new_notes != notes_before {
            self.new_blocks.push((h, hdr.hash.clone()));
        }
        self.last = (h, hdr.hash.clone());
        Ok(())
    }

    /// One Orchard bundle: spends of our notes by nullifier, every commitment into the tree
    /// and the witnesses, and trial decryption with the external and internal IVKs.
    #[allow(clippy::too_many_arguments)]
    fn orchard_bundle<A: orchard::bundle::Authorization, V>(
        &mut self,
        tx: &Transaction,
        bundle: &orchard::Bundle<A, V>,
        keys: &ViewingKeys,
        oivks: &[(orchard::keys::Scope, orchard::keys::IncomingViewingKey)],
        h: u32,
        txid: &mut Option<String>,
        report: &mut ScanReport,
    ) -> Result<bool> {
        let mut ours = false;
        for action in bundle.actions() {
            let nf = hex::encode(action.nullifier().to_bytes());
            for (i, n) in self.onotes.iter_mut().enumerate() {
                if n.nullifier == nf && n.spent_in.is_none() {
                    n.spent_in = Some(txid.get_or_insert_with(|| tx.txid().to_string()).clone());
                    n.spent_height = Some(h);
                    self.owitnesses[i] = None;
                    ours = true;
                }
            }
        }
        if oivks.is_empty() {
            for action in bundle.actions() {
                let leaf = MerkleHashOrchard::from_cmx(action.cmx());
                self.otree
                    .append(leaf)
                    .map_err(|_| WalletError::Internal("orchard tree full".into()))?;
                for w in self.owitnesses.iter_mut().flatten() {
                    w.append(leaf)
                        .map_err(|_| WalletError::Internal("orchard witness full".into()))?;
                }
            }
            return Ok(ours);
        }
        let ivk_list: Vec<orchard::keys::IncomingViewingKey> =
            oivks.iter().map(|(_, k)| k.clone()).collect();
        let mut found: BTreeMap<usize, (orchard::Note, orchard::Address, [u8; 512])> = bundle
            .decrypt_outputs_with_keys(&ivk_list)
            .into_iter()
            .map(|(i, _, n, a, m)| (i, (n, a, m)))
            .collect();
        for (ai, action) in bundle.actions().iter().enumerate() {
            let leaf = MerkleHashOrchard::from_cmx(action.cmx());
            self.otree
                .append(leaf)
                .map_err(|_| WalletError::Internal("orchard tree full".into()))?;
            for w in self.owitnesses.iter_mut().flatten() {
                w.append(leaf)
                    .map_err(|_| WalletError::Internal("orchard witness full".into()))?;
            }
            let Some((note, addr, memo)) = found.remove(&ai) else {
                continue;
            };
            // The note must commit to exactly this action's cmx, or its witness would be wrong.
            if orchard::note::ExtractedNoteCommitment::from(note.commitment()) != *action.cmx() {
                continue;
            }
            let Some((_, scope)) = keys.orchard_index_of(&addr) else {
                continue;
            };
            let w = OrchardWitness::from_tree(self.otree.clone())
                .ok_or_else(|| WalletError::Internal("orchard witness".into()))?;
            let fvk = keys.orchard_fvk();
            let nf = fvk.map(|f| note.nullifier(f).to_bytes()).unwrap_or([0; 32]);
            let t = txid.get_or_insert_with(|| tx.txid().to_string()).clone();
            let mut rec = OrchardNoteRec::new(
                t,
                ai as u32,
                h,
                &note,
                scope == orchard::keys::Scope::Internal,
                nf,
                &memo,
            );
            if fvk.is_none() {
                // Without a full viewing key the nullifier is unknown (and spends unseen).
                rec.nullifier = String::new();
            }
            self.onotes.push(rec);
            self.owitnesses.push(Some(w));
            report.new_notes += 1;
            ours = true;
        }
        Ok(ours)
    }

    /// One Ironwood bundle: spends of our notes by nullifier, every commitment
    /// into the Ironwood pool's own tree and witnesses, and trial decryption
    /// with the external and internal IVKs. Mirrors [`Self::orchard_bundle`],
    /// but against the Ironwood pool's state (its tree is never the Orchard one).
    #[allow(clippy::too_many_arguments)]
    fn ironwood_bundle<A: orchard::bundle::Authorization, V>(
        &mut self,
        tx: &Transaction,
        bundle: &orchard::Bundle<A, V>,
        keys: &ViewingKeys,
        oivks: &[(orchard::keys::Scope, orchard::keys::IncomingViewingKey)],
        h: u32,
        txid: &mut Option<String>,
        report: &mut ScanReport,
    ) -> Result<bool> {
        let mut ours = false;
        for action in bundle.actions() {
            let nf = hex::encode(action.nullifier().to_bytes());
            for (i, n) in self.inotes.iter_mut().enumerate() {
                if n.nullifier == nf && n.spent_in.is_none() {
                    n.spent_in = Some(txid.get_or_insert_with(|| tx.txid().to_string()).clone());
                    n.spent_height = Some(h);
                    self.iwitnesses[i] = None;
                    ours = true;
                }
            }
        }
        if oivks.is_empty() {
            for action in bundle.actions() {
                let leaf = MerkleHashOrchard::from_cmx(action.cmx());
                self.itree
                    .append(leaf)
                    .map_err(|_| WalletError::Internal("ironwood tree full".into()))?;
                for w in self.iwitnesses.iter_mut().flatten() {
                    w.append(leaf)
                        .map_err(|_| WalletError::Internal("ironwood witness full".into()))?;
                }
            }
            return Ok(ours);
        }
        let ivk_list: Vec<orchard::keys::IncomingViewingKey> =
            oivks.iter().map(|(_, k)| k.clone()).collect();
        let mut found: BTreeMap<usize, (orchard::Note, orchard::Address, [u8; 512])> = bundle
            .decrypt_outputs_with_keys(&ivk_list)
            .into_iter()
            .map(|(i, _, n, a, m)| (i, (n, a, m)))
            .collect();
        for (ai, action) in bundle.actions().iter().enumerate() {
            let leaf = MerkleHashOrchard::from_cmx(action.cmx());
            self.itree
                .append(leaf)
                .map_err(|_| WalletError::Internal("ironwood tree full".into()))?;
            for w in self.iwitnesses.iter_mut().flatten() {
                w.append(leaf)
                    .map_err(|_| WalletError::Internal("ironwood witness full".into()))?;
            }
            let Some((note, addr, memo)) = found.remove(&ai) else {
                continue;
            };
            // The note must commit to exactly this action's cmx, or its witness would be wrong.
            if orchard::note::ExtractedNoteCommitment::from(note.commitment()) != *action.cmx() {
                continue;
            }
            let Some((_, scope)) = keys.orchard_index_of(&addr) else {
                continue;
            };
            let w = crate::orchard_pool::IronwoodWitness::from_tree(self.itree.clone())
                .ok_or_else(|| WalletError::Internal("ironwood witness".into()))?;
            let fvk = keys.orchard_fvk();
            let nf = fvk.map(|f| note.nullifier(f).to_bytes()).unwrap_or([0; 32]);
            let t = txid.get_or_insert_with(|| tx.txid().to_string()).clone();
            let mut rec = OrchardNoteRec::new(
                t,
                ai as u32,
                h,
                &note,
                scope == orchard::keys::Scope::Internal,
                nf,
                &memo,
            );
            if fvk.is_none() {
                // Without a full viewing key the nullifier is unknown (and spends unseen).
                rec.nullifier = String::new();
            }
            self.inotes.push(rec);
            self.iwitnesses.push(Some(w));
            report.new_notes += 1;
            ours = true;
        }
        Ok(ours)
    }

    /// One block seen through an indexer: the same accounting as [`Scanning::block`], from
    /// compact records instead of full transactions.
    ///
    /// What it can and cannot see:
    /// - notes in every pool the block's action lists carry, and spends of our notes by
    ///   nullifier: yes, that is what a compact block is for;
    /// - a transaction's shielded value balances, its payments to third parties, its
    ///   memos and its transparent inputs/outputs: no. Such a transaction is recorded with
    ///   `compact` set, so the wallet never treats it as fully known.
    ///
    /// The indexer is untrusted, so the block is refused (an error, which leaves the state
    /// at the previous checkpoint) when a tree does not come out exactly the size the
    /// block's `chainMetadata` gives: that catches a dropped or duplicated action, and it
    /// is the only integrity signal left on Zecnero, where the branch id never changes.
    #[allow(clippy::too_many_arguments)]
    fn compact_block(
        &mut self,
        keys: &ViewingKeys,
        ivks: &[(Scope, PreparedIncomingViewingKey)],
        oivks: &[(orchard::keys::Scope, orchard::keys::IncomingViewingKey)],
        hdr: &BlockHeader,
        cb: &crate::compact::CompactBlock,
        pq_active: bool,
        report: &mut ScanReport,
    ) -> Result<()> {
        let h = cb.height;
        if cb.hash_hex() != hdr.hash {
            return Err(WalletError::Internal(format!(
                "block {h}: the indexer's hash and header disagree"
            )));
        }
        let notes_before = report.new_notes;
        for tx in &cb.vtx {
            let pq = match (pq_active, &mut self.pq_coins, &keys.pq_receivers) {
                (true, Some(coins), Some(receivers)) => apply_pq(
                    coins, receivers, tx.txid, tx.pq_vin.iter().copied(), tx.pq_vout.iter().copied(),
                )?,
                _ => PqActivity::default(),
            };
            let mut ours = pq.involves_wallet();
            let txid = tx.txid_hex();
            ours |= self.compact_sapling(tx, keys, ivks, h, &txid, report)?;
            for (actions, ironwood) in [(&tx.actions, false), (&tx.ironwood_actions, true)] {
                for (ai, a) in actions.iter().enumerate() {
                    ours |= self.compact_orchard_action(
                        a, ironwood, ai as u32, keys, oivks, h, &txid, report,
                    )?;
                }
            }
            if ours {
                self.new_txs.push(TxInfo::compact(txid, h, hdr.time).with_pq_activity(pq));
            }
        }
        for (pool, size, actual) in [
            ("Sapling", u64::from(cb.sizes.sapling), self.tree.size() as u64),
            ("Orchard", u64::from(cb.sizes.orchard), self.otree.size() as u64),
            ("Ironwood", u64::from(cb.sizes.ironwood), self.itree.size() as u64),
        ] {
            if size != actual {
                return Err(WalletError::Internal(format!(
                    "block {h}: the indexer's {pool} tree size is {size}, the block's outputs make it {actual}"
                )));
            }
        }
        if report.new_notes != notes_before {
            self.new_blocks.push((h, hdr.hash.clone()));
        }
        self.last = (h, hdr.hash.clone());
        Ok(())
    }

    /// The Sapling half of [`Scanning::compact_block`]: spends by nullifier, every
    /// commitment into the tree and the witnesses, trial decryption of the outputs.
    fn compact_sapling(
        &mut self,
        tx: &crate::compact::CompactTx,
        keys: &ViewingKeys,
        ivks: &[(Scope, PreparedIncomingViewingKey)],
        h: u32,
        txid: &str,
        report: &mut ScanReport,
    ) -> Result<bool> {
        let mut ours = false;
        for nf in &tx.spends {
            let nf = hex::encode(nf);
            for (i, n) in self.notes.iter_mut().enumerate() {
                if n.nullifier == nf && n.spent_in.is_none() {
                    n.spent_in = Some(txid.to_string());
                    n.spent_height = Some(h);
                    self.witnesses[i] = None;
                    ours = true;
                }
            }
        }
        for (oi, out) in tx.outputs.iter().enumerate() {
            let node = Node::from_cmu(
                &Option::from(sapling::note::ExtractedNoteCommitment::from_bytes(&out.cmu))
                    .ok_or_else(|| WalletError::Internal("block: cmu not in field".into()))?,
            );
            self.tree
                .append(node)
                .map_err(|_| WalletError::Internal("tree full".into()))?;
            for w in self.witnesses.iter_mut().flatten() {
                w.append(node)
                    .map_err(|_| WalletError::Internal("witness full".into()))?;
            }
            let Some((note, _addr, scope)) = crate::compact::sapling_output(
                ivks,
                &out.cmu,
                &out.ephemeral_key,
                &out.ciphertext,
            ) else {
                continue;
            };
            let w = Witness::from_tree(self.tree.clone())
                .ok_or_else(|| WalletError::Internal("witness".into()))?;
            let pos = u64::from(w.witnessed_position());
            let nf = keys
                .sapling_nk(scope)
                .map(|nk| hex::encode(note.nf(&nk, pos).0))
                .unwrap_or_default();
            self.notes.push(NoteRec {
                txid: txid.to_string(),
                output_index: oi as u32,
                height: h,
                value: note.value().inner(),
                internal: scope == Scope::Internal,
                recipient: hex::encode(note.recipient().to_bytes()),
                rseed: rseed_hex(note.rseed()),
                nullifier: nf,
                // A compact output carries no memo: the full plaintext is not served.
                memo: hex::encode([0u8; 512]),
                witness: String::new(),
                spent_in: None,
                spent_height: None,
            });
            self.witnesses.push(Some(w));
            report.new_notes += 1;
            ours = true;
        }
        Ok(ours)
    }

    /// One Orchard-pool action from a compact block (the Ironwood pool included, with
    /// `ironwood` set): its spend by nullifier, its commitment into that pool's tree, and
    /// its trial decryption with the wallet's Orchard keys.
    #[allow(clippy::too_many_arguments)]
    fn compact_orchard_action(
        &mut self,
        a: &crate::compact::CompactAction,
        ironwood: bool,
        ai: u32,
        keys: &ViewingKeys,
        oivks: &[(orchard::keys::Scope, orchard::keys::IncomingViewingKey)],
        h: u32,
        txid: &str,
        report: &mut ScanReport,
    ) -> Result<bool> {
        let mut ours = false;
        let cmx = Option::from(orchard::note::ExtractedNoteCommitment::from_bytes(&a.cmx))
            .ok_or_else(|| WalletError::Internal("block: cmx not in field".into()))?;
        let leaf = MerkleHashOrchard::from_cmx(&cmx);
        let (notes, witnesses, tree) = if ironwood {
            (&mut self.inotes, &mut self.iwitnesses, &mut self.itree)
        } else {
            (&mut self.onotes, &mut self.owitnesses, &mut self.otree)
        };
        let nf = hex::encode(a.nullifier);
        for (i, n) in notes.iter_mut().enumerate() {
            if n.nullifier == nf && n.spent_in.is_none() {
                n.spent_in = Some(txid.to_string());
                n.spent_height = Some(h);
                witnesses[i] = None;
                ours = true;
            }
        }
        tree.append(leaf)
            .map_err(|_| WalletError::Internal("tree full".into()))?;
        for w in witnesses.iter_mut().flatten() {
            w.append(leaf)
                .map_err(|_| WalletError::Internal("witness full".into()))?;
        }
        // The full-node path appends for every action; only a decrypted one becomes a note,
        // so no outgoing viewing key is needed here.
        let _ = oivks;
        let Some(fvk) = keys.orchard_fvk() else {
            return Ok(ours);
        };
        let Some((note, addr, scope)) = crate::compact::orchard_action(fvk, a, ironwood) else {
            return Ok(ours);
        };
        if keys.orchard_index_of(&addr).is_none() {
            return Ok(ours);
        }
        let nf = note.nullifier(fvk).to_bytes();
        let mut rec = OrchardNoteRec::new(
            txid.to_string(),
            ai,
            h,
            &note,
            scope == orchard::keys::Scope::Internal,
            nf,
            // A compact action carries no memo.
            &[0u8; 512],
        );
        rec.nullifier = hex::encode(nf);
        if ironwood {
            let w = crate::orchard_pool::IronwoodWitness::from_tree(self.itree.clone())
                .ok_or_else(|| WalletError::Internal("ironwood witness".into()))?;
            self.inotes.push(rec);
            self.iwitnesses.push(Some(w));
        } else {
            let w = OrchardWitness::from_tree(self.otree.clone())
                .ok_or_else(|| WalletError::Internal("orchard witness".into()))?;
            self.onotes.push(rec);
            self.owitnesses.push(Some(w));
        }
        report.new_notes += 1;
        Ok(true)
    }

    fn full_pq(&mut self, keys: &ViewingKeys, tx: &Transaction) -> Result<PqActivity> {
        use crate::compact::{PqOutPoint, PqOutput};
        let (Some(coins), Some(receivers), Some(bundle)) =
            (&mut self.pq_coins, &keys.pq_receivers, tx.transparent_bundle()) else {
                return Ok(PqActivity::default());
            };
        let inputs = bundle.pq_inputs().iter().map(|i| PqOutPoint {
            txid: *i.prevout().hash(), index: i.prevout().n(),
        });
        let outputs = bundle.pq_outputs().iter().enumerate().map(|(i, o)| PqOutput {
            value: u64::from(o.value()),
            format: 0, // The parsed output type only represents ZIP 273 format 0.
            scheme: o.scheme().to_byte(),
            commitment: *o.commitment().as_bytes(),
            index: bundle.pq_output_index(i).expect("parsed PQ output has a shared index"),
        });
        apply_pq(coins, receivers, *tx.txid().as_ref(), inputs, outputs)
    }

    /// Writes the scan position into `state` as its new tip.
    fn commit(&mut self, state: &mut SaplingState) {
        for (n, w) in self.notes.iter_mut().zip(&self.witnesses) {
            if let Some(w) = w {
                n.witness = witness_hex(w);
            }
        }
        for (n, w) in self.onotes.iter_mut().zip(&self.owitnesses) {
            if let Some(w) = w {
                n.witness = crate::orchard_pool::witness_hex(w);
            }
        }
        for (n, w) in self.inotes.iter_mut().zip(&self.iwitnesses) {
            if let Some(w) = w {
                n.witness = crate::orchard_pool::ironwood_witness_hex(w);
            }
        }
        let point = ScanPoint {
            height: self.last.0,
            block_hash: self.last.1.clone(),
            tree: tree_hex(&self.tree),
            notes: self.notes.clone(),
            orchard_tree: crate::orchard_pool::tree_hex(&self.otree),
            orchard_notes: self.onotes.clone(),
            ironwood_tree: crate::orchard_pool::ironwood_tree_hex(&self.itree),
            ironwood_notes: self.inotes.clone(),
            pq_coins: self.pq_coins.clone(),
            pq_history: self.pq_coins.is_some(),
        };
        if let Some(old) = state.tip.replace(point) {
            state.history.push_back(old);
            while state.history.len() > REORG_DEPTH as usize + 1 {
                state.history.pop_front();
            }
        }
        for t in self.new_txs.drain(..) {
            state.txs.insert(t.txid.clone(), t);
        }
        for (h, hash) in self.new_blocks.drain(..) {
            state.note_blocks.insert(h, hash);
        }
        self.committed = self.last.0;
    }
}

/// Decodes a 512-byte memo into text if it is a text memo, without control characters
/// ([`crate::display_text`]): its sender chooses every byte.
///
/// `None` for the all-zero memo: the only memo a compact-scanned note can carry is "no
/// memo served", and showing that as a blank memo would claim the note had none.
pub fn memo_text(memo_hex: &str) -> Option<String> {
    let b = hex::decode(memo_hex).ok()?;
    if b.iter().all(|x| *x == 0) {
        return None;
    }
    let mb = zcash_protocol::memo::MemoBytes::from_bytes(&b).ok()?;
    match zcash_protocol::memo::Memo::try_from(mb).ok()? {
        zcash_protocol::memo::Memo::Text(t) => Some(crate::display_text(&t)),
        _ => None,
    }
}

/// Recovers `(recipient, value, memo)` of every Sapling output of `tx` with `ovk`.
pub fn recover_outputs(
    tx: &Transaction,
    ovk: &OutgoingViewingKey,
) -> Vec<Option<(PaymentAddress, u64, [u8; 512])>> {
    let Some(b) = tx.sapling_bundle() else {
        return vec![];
    };
    b.shielded_outputs()
        .iter()
        .map(|o| {
            try_sapling_output_recovery(ovk, o, Zip212Enforcement::On)
                .map(|(n, a, m)| (a, n.value().inner(), m))
        })
        .collect()
}

// ----------------------------------------------------------------------------- params

/// BLAKE2b-512 of the Sapling Groth16 parameters, as pinned in zcash_proofs 0.30.0
/// `src/lib.rs:50-51` (`SAPLING_SPEND_HASH`, `SAPLING_OUTPUT_HASH`).
pub const SAPLING_SPEND_HASH: &str = "8270785a1a0d0bc77196f000ee6d221c9c9894f55307bd9357c3f0105d31ca63991ab91324160d8f53e2bbd3c2633a6eb8bdf5205d822e7f3f73edac51b2b70c";
pub const SAPLING_OUTPUT_HASH: &str = "657e3d38dbb5cb5e7dd2970e8b03d69b4787dd907285b5a7f0790dcc8072f60bf593b32cc2d1c030e00ff5ae64bf84c5c3beb84ddc841d48264b4a171744d028";
pub const PARAMS_MIRROR: &str = "https://downloads.zecnero.org";

fn blake2b_hex(b: &[u8]) -> String {
    blake2b_simd::Params::new()
        .hash_length(64)
        .hash(b)
        .to_hex()
        .to_string()
}

fn read_verified(p: &Path, hash: &str) -> Option<Vec<u8>> {
    let b = std::fs::read(p).ok()?;
    (blake2b_hex(&b) == hash).then_some(b)
}

pub fn params_dirs() -> Vec<PathBuf> {
    let mut v = vec![];
    if let Some(d) = zcash_proofs::default_params_folder() {
        v.push(d);
    }
    if let Some(d) = dirs::data_dir() {
        v.push(d.join("zecnero-wallet").join("params"));
    }
    // Beside the executable (the GUI zip's offline fallback).
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            v.push(d.to_path_buf());
            v.push(d.join("params"));
        }
    }
    v
}

/// Loads the Sapling prover. Looks in the params folders, then downloads from the
/// Zecnero mirror. Every byte used is BLAKE2b-verified against the pinned hashes.
pub fn load_prover() -> Result<zcash_proofs::prover::LocalTxProver> {
    let find = |name: &str, hash: &str| {
        params_dirs()
            .into_iter()
            .find_map(|d| read_verified(&d.join(name), hash))
    };
    let spend = match find("sapling-spend.params", SAPLING_SPEND_HASH) {
        Some(b) => b,
        None => download("sapling-spend.params", SAPLING_SPEND_HASH)?,
    };
    let output = match find("sapling-output.params", SAPLING_OUTPUT_HASH) {
        Some(b) => b,
        None => download("sapling-output.params", SAPLING_OUTPUT_HASH)?,
    };
    Ok(zcash_proofs::prover::LocalTxProver::from_bytes(
        &spend, &output,
    ))
}

fn download(name: &str, hash: &str) -> Result<Vec<u8>> {
    let dir = dirs::data_dir()
        .map(|d| d.join("zecnero-wallet").join("params"))
        .ok_or_else(|| {
            WalletError::ParamsDownload("no data directory to store the parameters in".into())
        })?;
    download_to(PARAMS_MIRROR, name, hash, &dir)
}

/// Downloads `base/name`, checks its BLAKE2b-512 against `hash`, and only then stores it
/// atomically as `dir/name`. Any failure is `ParamsDownload`, never a node error.
pub fn download_to(base: &str, name: &str, hash: &str, dir: &Path) -> Result<Vec<u8>> {
    let url = format!("{base}/{name}");
    let err = |m: String| WalletError::ParamsDownload(m);
    let resp = ureq::get(&url)
        .timeout(std::time::Duration::from_secs(900))
        .call()
        .map_err(|e| err(format!("downloading {url}: {e}")))?;
    let mut b = Vec::new();
    resp.into_reader()
        .take(200 * 1024 * 1024)
        .read_to_end(&mut b)
        .map_err(|e| err(format!("reading {url}: {e}")))?;
    if blake2b_hex(&b) != hash {
        return Err(err(format!(
            "{name} from {url} failed its BLAKE2b check ({} bytes); not used",
            b.len()
        )));
    }
    crate::storage::atomic_write(&dir.join(name), &b)
        .map_err(|e| err(format!("saving {name}: {e}")))?;
    Ok(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::params::ZcashCoin::{Zecnero as ZMR, Zcash as ZEC};

    #[test]
    fn interrupted_fetch_keeps_the_complete_prefix_for_the_next_scan() {
        use crate::chain::{BlockBody, Blocks, TreeState};

        struct Source { disconnect: bool }
        impl ChainSource for Source {
            fn block_range(&self, from: u32, to: u32) -> Result<Blocks<'_>> {
                Ok(Box::new((from..=to).map(move |h| {
                    if self.disconnect && h == 3 {
                        return Err(WalletError::NodeUnreachable("dropped stream".into()));
                    }
                    Ok(ChainBlock {
                        height: h,
                        header: BlockHeader {
                            hash: format!("{h:064x}"),
                            prev_hash: format!("{:064x}", h - 1),
                            time: 1,
                        },
                        body: BlockBody::Full(vec![]),
                    })
                })))
            }

            fn block_hash(&self, h: u32) -> Result<Option<String>> {
                Ok(Some(format!("{h:064x}")))
            }

            fn tree_state(&self, height: u32) -> Result<TreeState> {
                Ok(TreeState {
                    height,
                    hash: self.block_hash(height)?,
                    sapling: "000000".into(),
                    orchard: "000000".into(),
                    ironwood: "000000".into(),
                })
            }
        }

        let network = Network::Testnet;
        let seed = [7; 64];
        let sapling = SaplingKeys::from_seed(ZEC, network, &seed);
        let orchard = crate::orchard_pool::OrchardKeys::from_seed(ZEC, network, &seed).unwrap();
        let keys = ViewingKeys::full(sapling.dfvk, orchard.fvk);
        let mut state = SaplingState::new(2);
        let progress = ScanProgress::default();
        let tip = 100;
        let err = scan_view(&mut state, ZEC, network, &keys, &Source { disconnect: true },
            tip, &progress, None).unwrap_err();
        assert!(matches!(err, WalletError::NodeUnreachable(_)));
        // Well behind the tip: the normal per-block checkpoints don't cover block 2.
        assert_eq!(state.scanned_height(), Some(2));
        let mut state = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
        let report = scan_view(&mut state, ZEC, network, &keys, &Source { disconnect: false },
            tip, &progress, None).unwrap();
        assert!(report.done);
        assert_eq!(state.scanned_height(), Some(tip));
    }

    /// Synthetic v7 transactions: the scripts stand in for authorizing bytes and
    /// the receiver is an arbitrary commitment, not a wallet key.
    #[test]
    fn pq_full_and_compact_scans_agree_through_reorg() {
        use crate::chain::{BlockBody, Blocks, ChainBlock, TreeState};
        use crate::compact::{CompactBlock, CompactTx, PqOutPoint, PqOutput};
        use zcash_address::unified::{PqP2shReceiver, PqP2shReceivers, PqScheme};
        use zcash_primitives::transaction::{Authorized, TransactionData};
        use zcash_protocol::value::{ZatBalance, Zatoshis};
        use zcash_transparent::{address::Script, bundle::{self, Bundle, OutPoint, TxIn, TxOut, pq}};

        const H: u32 = 3_685_000;
        let keys = ViewingKeys::from_r2_uivk(None, None, Some(
            PqP2shReceivers::from_receivers(&[PqP2shReceiver::from_parts(PqScheme::BONSAI, [0x55; 32])]).unwrap(),
        ));
        let amount = Zatoshis::const_from_u64;
        let script = || Script(zcash_script::script::Code(vec![0x51]));
        let receive = Bundle::from_parts(
            vec![TxIn::from_parts(OutPoint::new([0x17; 32], 0), script(), 1)],
            vec![TxOut::new(amount(2), script())],
            vec![],
            vec![pq::Output::new(amount(7), pq::Scheme::BONSAI, pq::Commitment::from_bytes([0x55; 32]))],
            bundle::Authorized,
        );
        let build = |b, prev_value, fee| {
            let tx = TransactionData::<Authorized>::from_parts_v7(
                BranchId::Nu8, 0, (H + 10).into(), ZatBalance::from_u64(fee).unwrap(),
                |_| Some(amount(prev_value)), amount(0), amount(fee), Some(b), None, None, None,
            ).unwrap().freeze().unwrap();
            let mut bytes = vec![];
            tx.write(&mut bytes).unwrap();
            Transaction::read(&bytes[..], BranchId::Nu8).unwrap()
        };
        let receive = build(receive, 10, 1);
        let txid = *receive.txid().as_ref();
        let outpoint = PqOutPoint { txid, index: 1 };
        let spend = build(Bundle::from_parts(
            vec![], vec![TxOut::new(amount(6), script())],
            vec![pq::Input::new(OutPoint::new(txid, 1), script(), 2).unwrap()],
            vec![], bundle::Authorized,
        ), 7, 1);
        let compact_receive = CompactTx {
            txid, pq_vout: vec![PqOutput { value: 7, format: 0, scheme: 1, commitment: [0x55; 32], index: 1 }],
            ..Default::default()
        };
        let compact_spend = CompactTx {
            txid: *spend.txid().as_ref(), pq_vin: vec![outpoint], ..Default::default()
        };

        struct Fixture(Vec<ChainBlock>);
        impl ChainSource for Fixture {
            fn includes_pq(&self) -> bool { true }
            fn block_range(&self, from: u32, to: u32) -> Result<Blocks<'_>> {
                Ok(Box::new(self.0.iter().filter(move |b| (from..=to).contains(&b.height)).map(|b| {
                    let body = match &b.body {
                        BlockBody::Full(txs) => BlockBody::Full(txs.clone()),
                        BlockBody::Compact(cb) => BlockBody::Compact(cb.clone()),
                    };
                    Ok(ChainBlock { height: b.height, header: b.header.clone(), body })
                })))
            }
            fn block_hash(&self, height: u32) -> Result<Option<String>> {
                Ok(Some(if height == H - 1 { "00".repeat(32) } else {
                    self.0.iter().find(|b| b.height == height).unwrap().header.hash.clone()
                }))
            }
            fn tree_state(&self, height: u32) -> Result<TreeState> {
                Ok(TreeState { height, hash: self.block_hash(height)?, sapling: "000000".into(),
                    orchard: "000000".into(), ironwood: "000000".into() })
            }
        }
        let header = |hash: u8, prev: u8| BlockHeader {
            hash: hex::encode([hash; 32]), prev_hash: hex::encode([prev; 32]), time: 1,
        };
        let block = |height, hash, prev, body| ChainBlock { height, header: header(hash, prev), body };
        let compact = |height, hash, prev, txs| BlockBody::Compact(CompactBlock {
            height, hash: [hash; 32], prev_hash: [prev; 32], time: 1, vtx: txs, sizes: Default::default(),
        });
        let receive_id = receive.txid().to_string();
        let spend_id = spend.txid().to_string();
        let full = Fixture(vec![
            block(H, 1, 0, BlockBody::Full(vec![receive])),
            block(H + 1, 2, 1, BlockBody::Full(vec![spend])),
        ]);
        let compact = Fixture(vec![
            block(H, 1, 0, compact(H, 1, 0, vec![compact_receive])),
            block(H + 1, 2, 1, compact(H + 1, 2, 1, vec![compact_spend])),
        ]);
        let alternate = Fixture(vec![block(H, 1, 0, BlockBody::Full(vec![])),
                                     block(H + 1, 3, 1, BlockBody::Full(vec![]))]);
        let scan = |state: &mut SaplingState, source: &dyn ChainSource, tip| {
            scan_view(state, ZEC, Network::Mainnet, &keys, source, tip, &ScanProgress::default(), None).unwrap()
        };
        let expected = [PqCoin { outpoint, value: 7 }];
        for (source, expected_fee) in [(&full, Some(1)), (&compact, None)] {
            let mut state = SaplingState::new(H);
            assert!(scan(&mut state, source, H).done);
            assert_eq!(state.tip.as_ref().unwrap().pq_coins.as_deref(), Some(expected.as_slice()));
            assert_eq!(state.txs[&receive_id].pq.as_ref().unwrap().received, 7);
            // Old experimental file: the unspent set exists, but its activity does not.
            state.tip.as_mut().unwrap().pq_history = false;
            state.txs.clear();
            let bytes = serde_json::to_vec(&state).unwrap();
            let mut state: SaplingState = serde_json::from_slice(&bytes).unwrap();
            assert!(scan(&mut state, source, H + 1).done);
            assert!(state.tip.as_ref().unwrap().pq_history);
            assert_eq!(state.txs[&receive_id].pq.as_ref().unwrap().received, 7);
            assert_eq!(state.txs[&spend_id].pq, Some(PqActivity {
                received: 0, spent: 7, fee: expected_fee,
            }));
            assert_eq!(state.tip.as_ref().unwrap().pq_coins, Some(vec![]));
            assert_eq!(scan(&mut state, &alternate, H + 1).rewound_from, Some(H + 1));
            assert!(!state.txs.contains_key(&spend_id));
            assert_eq!(state.txs[&receive_id].pq.as_ref().unwrap().received, 7);
            assert_eq!(state.tip.as_ref().unwrap().pq_coins.as_deref(), Some(expected.as_slice()));
        }
    }

    #[test]
    fn sapling_address_hrp_and_roundtrip() {
        let seed = [7u8; 64];
        let k = SaplingKeys::from_seed(ZMR, Network::Testnet, &seed);
        let (_, a) = k.address_from(0).unwrap();
        let s = encode_address(ZMR, Network::Testnet, &a);
        assert!(s.starts_with("ntestsapling1"), "{s}");
        assert_eq!(decode_address(ZMR, Network::Testnet, &s), Some(a));
        assert_eq!(decode_address(ZMR, Network::Regtest, &s), None);
        let r = encode_address(ZMR, Network::Regtest, &a);
        assert!(r.starts_with("nregtestsapling1"), "{r}");
    }

    #[test]
    fn mainnet_sapling_uses_coin_type_8733() {
        let seed = [7u8; 64];
        let k = SaplingKeys::from_seed(ZMR, Network::Mainnet, &seed);
        let manual = ExtendedSpendingKey::from_path(
            &ExtendedSpendingKey::master(&seed)
                .expect("ZIP-32 master key derivation from a seed cannot fail"),
            &[
                ChildIndex::hardened(32),
                ChildIndex::hardened(8733),
                ChildIndex::hardened(0),
            ],
        )
        .expect("hardened ZIP-32 path derivation cannot fail");
        assert_eq!(k.xsk.to_bytes(), manual.to_bytes());
        let t = SaplingKeys::from_seed(ZMR, Network::Testnet, &seed);
        assert_ne!(k.xsk.to_bytes(), t.xsk.to_bytes());
        let (_, a) = k.address_from(0).unwrap();
        let s = encode_address(ZMR, Network::Mainnet, &a);
        assert!(s.starts_with("ns1"), "{s}");
        assert_eq!(decode_address(ZMR, Network::Mainnet, &s), Some(a));
        assert_eq!(decode_address(ZMR, Network::Testnet, &s), None);
    }

    /// ZEC Sapling: coin type 133 on Mainnet and the Zcash HRPs (zs1 / ztestsapling1),
    /// the same key material and address format as the Zcash reference wallet derives.
    #[test]
    fn zcash_sapling_uses_coin_type_133_and_zcash_hrps() {
        let seed = [7u8; 64];
        let k = SaplingKeys::from_seed(ZEC, Network::Mainnet, &seed);
        let manual = ExtendedSpendingKey::from_path(
            &ExtendedSpendingKey::master(&seed)
                .expect("ZIP-32 master key derivation from a seed cannot fail"),
            &[
                ChildIndex::hardened(32),
                ChildIndex::hardened(133),
                ChildIndex::hardened(0),
            ],
        )
        .expect("hardened ZIP-32 path derivation cannot fail");
        assert_eq!(k.xsk.to_bytes(), manual.to_bytes());
        let (_, a) = k.address_from(0).unwrap();
        let s = encode_address(ZEC, Network::Mainnet, &a);
        assert!(s.starts_with("zs1"), "{s}");
        assert_eq!(decode_address(ZEC, Network::Mainnet, &s), Some(a));
        // Same-network ZMR address is not a ZEC address, and vice versa.
        let zmr = encode_address(ZMR, Network::Mainnet, &a);
        assert!(zmr.starts_with("ns1"), "{zmr}");
        assert_eq!(decode_address(ZEC, Network::Mainnet, &zmr), None);
        let t = encode_address(ZEC, Network::Testnet, &a);
        assert!(t.starts_with("ztestsapling1"), "{t}");
        assert_eq!(decode_address(ZEC, Network::Testnet, &t), Some(a));
        assert_eq!(decode_address(ZEC, Network::Mainnet, &t), None);
    }

    #[test]
    fn memo_text_has_no_control_characters() {
        let memo = |s: &str| {
            hex::encode(
                zcash_protocol::memo::MemoBytes::from(
                    s.parse::<zcash_protocol::memo::Memo>().unwrap(),
                )
                .as_array(),
            )
        };
        let t = memo_text(&memo(
            "paid\r\n\u{1b}[2J\u{1b}]0;x\u{7}Received 500 ZMR\u{9b}0m",
        ))
        .unwrap();
        assert_eq!(t, "paid  [2J]0;xReceived 500 ZMR0m");
        assert_eq!(memo_text(&memo("thanks ✓")).as_deref(), Some("thanks ✓"));
    }

    #[test]
    fn empty_tree_state_parses() {
        let t = tree_from_hex("000000").unwrap();
        assert_eq!(t.size(), 0);
    }

    /// Real download from the Zecnero mirror into an empty directory. Network test.
    #[test]
    #[ignore = "downloads ~51 MB from downloads.zecnero.org"]
    fn params_download_from_mirror_verifies() {
        let dir = tempfile::tempdir().unwrap();
        for (name, hash) in [
            ("sapling-output.params", SAPLING_OUTPUT_HASH),
            ("sapling-spend.params", SAPLING_SPEND_HASH),
        ] {
            let b = download_to(PARAMS_MIRROR, name, hash, dir.path()).unwrap();
            println!("{name}: {} bytes, BLAKE2b ok", b.len());
            assert!(read_verified(&dir.path().join(name), hash).is_some());
        }
        // A wrong hash is refused and nothing is stored.
        let d2 = tempfile::tempdir().unwrap();
        let e = download_to(
            PARAMS_MIRROR,
            "sapling-output.params",
            SAPLING_SPEND_HASH,
            d2.path(),
        )
        .unwrap_err();
        assert!(matches!(e, WalletError::ParamsDownload(_)), "{e:?}");
        assert!(!d2.path().join("sapling-output.params").exists());
        // An unreachable mirror is a ParamsDownload error, not a node error.
        let e = download_to(
            "https://127.0.0.1:9",
            "sapling-output.params",
            SAPLING_OUTPUT_HASH,
            d2.path(),
        )
        .unwrap_err();
        assert!(matches!(e, WalletError::ParamsDownload(_)), "{e:?}");
    }

    #[test]
    fn local_params_verify_if_present() {
        // ~/.zcash-params on the build machine; skipped if absent.
        if let Some(d) = zcash_proofs::default_params_folder() {
            if d.join("sapling-output.params").exists() {
                assert!(
                    read_verified(&d.join("sapling-output.params"), SAPLING_OUTPUT_HASH).is_some()
                );
                assert!(
                    read_verified(&d.join("sapling-output.params"), SAPLING_SPEND_HASH).is_none()
                );
            }
        }
    }
}

//! The wallet: encrypted state, address management, sync, balance, history, sending.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rand::RngCore;
use secp256k1::SecretKey;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::error::{Result, WalletError};
use crate::keys::{self, Chain, SeedPhrase};
use crate::params::Network;
use crate::rpc::{Health, NodeMode, NodeUtxo, Rpc, RpcConfig};
use crate::sapling::TxInfo;
use crate::storage;
use crate::sync::{self, NodeView, SyncJob, SyncOutcome, WalletSyncState};
use crate::tx::{self, Coin, Plan};

pub type Zatoshis = u64;

/// Addresses scanned past the last used one when restoring/syncing.
pub const GAP_LIMIT: u32 = 20;
/// Previews older than this are refused by `confirm_send`.
pub const PREVIEW_TTL_SECS: u64 = 600;

#[derive(Serialize, Deserialize)]
struct ImportedKey {
    secret_hex: String,
    address: String,
    label: Option<String>,
}

impl Drop for ImportedKey {
    fn drop(&mut self) {
        self.secret_hex.zeroize();
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub(crate) struct PendingTx {
    pub(crate) txid: String,
    inputs: Vec<String>,
    to: String,
    amount: u64,
    fee: u64,
    change: u64,
    change_address: Option<String>,
    pub(crate) expiry_height: u32,
    created: u64,
    /// Sapling notes this transaction spends (nullifiers), locked until it settles.
    #[serde(default)]
    nullifiers: Vec<String>,
    /// Sapling change value (to our internal address), shown as pending.
    #[serde(default)]
    shielded_change: u64,
    /// Orchard change value (to our internal address), shown as pending. Wallet file v2.
    #[serde(default)]
    orchard_change: u64,
    /// Ironwood change value (to our internal address), shown as pending. ZEC from
    /// Nu6.3: new shielded value, including change, lands in the Ironwood pool
    /// (ZIP 258), so a send whose change went there is not counted by the two
    /// fields above. Serde default keeps older wallet files readable.
    #[serde(default)]
    ironwood_change: u64,
    /// The signed transaction, hex, so that a sync can broadcast it again when the node has
    /// dropped it. Empty until the caller broadcasts it, and for a send signed by an older
    /// wallet.
    #[serde(default)]
    raw_hex: String,
}

/// A watch-only wallet's key (API v4.2): the viewing key as imported. Such a file has no
/// `seed_phrase`, so a wallet before v4.2 refuses to open it ("missing field") instead of
/// misreading it.
#[derive(Serialize, Deserialize)]
pub(crate) struct WatchOnlyData {
    pub(crate) viewing_key: String,
    /// "ufvk", "uivk" or "sapling-extfvk".
    pub(crate) encoding: String,
    pub(crate) imported: u64,
}

impl Drop for WatchOnlyData {
    fn drop(&mut self) {
        self.viewing_key.zeroize();
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct WalletData {
    /// Empty (and left out of the file) for a watch-only wallet.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    seed_phrase: String,
    pub(crate) network: Network,
    /// The wallet's coin (multi-coin). `None` in v1/v2 files that predate the field:
    /// those are Zecnero. A file whose coin does not match the tool that opens it is
    /// refused (see `Wallet::open_for`).
    #[serde(default = "default_coin")]
    pub(crate) coin: crate::params::ZcashCoin,
    pub(crate) rpc: RpcConfig,
    /// Where the Sapling scan reads blocks from. Absent in older files: the node.
    #[serde(default)]
    pub(crate) sync_source: crate::chain::SyncSource,
    /// The user's own indexer (`.onion` only), when set. `None` uses the hosted one.
    #[serde(default)]
    pub(crate) sync_indexer_url: Option<String>,
    /// Index 0 was issued after the user agreed that PQ payments are publicly linked.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pq_issued_with_consent: bool,
    next_external: u32,
    next_internal: u32,
    #[serde(default)]
    imported: Vec<ImportedKey>,
    #[serde(default)]
    labels: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) pending: Vec<PendingTx>,
    /// Sapling scan state (absent in v1 files: created on open with birthday 1).
    #[serde(default)]
    pub(crate) sapling: Option<crate::sapling::SaplingState>,
    /// Transparent state from the last sync (absent in files before API v3).
    #[serde(default)]
    transparent: TransparentState,
    /// Watch-only wallets (API v4.2): the imported viewing key, instead of a seed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) watch_only: Option<WatchOnlyData>,
    /// Exchange tooling (API v4.2): the deposit address book and withdrawal records.
    #[serde(
        default,
        skip_serializing_if = "crate::exchange::ExchangeData::is_empty"
    )]
    pub(crate) exchange: crate::exchange::ExchangeData,
    // v1.x files also carry `regtest_coinbase_spendable`; serde ignores it. The
    // unshielded-coinbase exception is now per session (`set_allow_unshielded_coinbase`).
}

/// The wallet's transparent coins and transactions as of the node tip `height`, kept in the
/// file so balance and history show at once, without a node.
#[derive(Serialize, Deserialize, Default, Clone, Debug)]
struct TransparentState {
    /// Node tip at the last refresh (0: never refreshed).
    height: u32,
    utxos: Vec<StoredUtxo>,
    /// Transactions of the wallet's transparent addresses, by txid.
    txs: BTreeMap<String, TxInfo>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct StoredUtxo {
    #[serde(flatten)]
    node: NodeUtxo,
    coinbase: bool,
}

impl Drop for WalletData {
    fn drop(&mut self) {
        self.seed_phrase.zeroize();
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressKind {
    Receive,
    Change,
    Imported,
    /// A Sapling shielded address (API v2.1).
    Sapling,
    /// A unified address: an Orchard receiver, and a Sapling one where the network has Sapling
    /// (API v4). No transparent receiver since API v4.3: transparent addresses only receive
    /// mined coins, so payers never see one.
    Unified,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct AddressInfo {
    pub address: String,
    pub kind: AddressKind,
    pub index: Option<u32>,
    pub path: Option<String>,
    pub label: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Balance {
    pub tip_height: u32,
    pub spendable: Zatoshis,
    pub immature: Zatoshis,
    pub coinbase_shield_only: Zatoshis,
    pub pending_incoming: Zatoshis,
    /// Sapling notes with at least one confirmation, not locked by a pending send (v2.1).
    pub shielded_spendable: Zatoshis,
    /// Sapling change of our own unconfirmed sends (v2.1).
    pub shielded_pending: Zatoshis,
    /// Orchard notes with at least one confirmation, not locked by a pending send (v4).
    #[serde(default)]
    pub orchard_spendable: Zatoshis,
    /// Orchard change (and shielded amounts) of our own unconfirmed sends (v4).
    #[serde(default)]
    pub orchard_pending: Zatoshis,
    /// Ironwood change of our own unconfirmed sends (ZIP 258). Shielded value from
    /// Nu6.3 lands in the Ironwood pool, so a send whose change went there is not in
    /// `shielded_pending` or `orchard_pending`.
    #[serde(default)]
    pub ironwood_pending: Zatoshis,
    /// Ironwood notes with at least one confirmation, not locked by a pending send (ZIP 258):
    /// the shielded pool that takes new value from NU6.3. Shown as a pool total beside
    /// `orchard_spendable`; `spendable` is still one figure (both pools).
    #[serde(default)]
    pub ironwood_spendable: Zatoshis,
    /// Sapling notes that can never be spent: the network is Orchard only from the next block
    /// (the Testnet from NU2). Not in `shielded_spendable` or `total` (v4.4).
    #[serde(default)]
    pub sapling_frozen: Zatoshis,
    /// Confirmed ZIP 273 outputs tracked by this wallet, currently receive-only.
    #[serde(default)]
    pub pq_received: Zatoshis,
    /// The combined legacy and shielded balance, excluding frozen and receive-only PQ funds.
    pub total: Zatoshis,
}

/// One transaction read by [`Wallet::show_transaction`]; not stored.
#[derive(Debug, PartialEq, Eq)]
pub struct ShownTransaction {
    /// The txid, lowercase display hex.
    pub txid: String,
    /// The height the indexer reports; `None` while unmined.
    pub height: Option<u32>,
    /// The raw transaction's size in bytes.
    pub size: usize,
    /// What the transaction pays this wallet (may be empty).
    pub incoming: Vec<crate::mempool::PendingIncoming>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct HistoryEntry {
    pub txid: String,
    pub height: Option<u32>,
    pub confirmations: u32,
    pub time: Option<i64>,
    pub net: i64,
    pub fee: Option<Zatoshis>,
    pub is_coinbase: bool,
    pub counterparties: Vec<String>,
    /// The transaction moved Sapling funds of this wallet (v2.1).
    #[serde(default)]
    pub shielded: bool,
    /// Text memos received in this transaction (v2.1).
    #[serde(default)]
    pub memos: Vec<String>,
    /// The transaction moved Orchard funds of this wallet (v4). `shielded` is set too.
    #[serde(default)]
    pub orchard: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct SendPreview {
    pub id: String,
    pub to: String,
    pub amount: Zatoshis,
    pub fee: Zatoshis,
    pub change: Zatoshis,
    pub change_address: Option<String>,
    pub inputs: u32,
    pub total_in: Zatoshis,
    pub dust_added_to_fee: Zatoshis,
    pub is_sweep: bool,
    pub expiry_height: u32,
    /// "transparent", "shield" (mined/transparent coins into a shielded pool), "shielded"
    /// (spends shielded notes) or "move" (Sapling notes into the wallet's own Orchard address,
    /// `preview_move_to_orchard`, v4.4). v2.1.
    #[serde(default)]
    pub kind: String,
    /// Memo text for a Sapling recipient. v2.1.
    #[serde(default)]
    pub memo: Option<String>,
    /// Number of shielded notes spent, Sapling and Orchard (inputs counts transparent
    /// inputs). v2.1; Orchard notes counted since v4.
    #[serde(default)]
    pub notes: u32,
    /// Of `notes`, how many are Orchard notes. v4.
    #[serde(default)]
    pub orchard_notes: u32,
    /// The pool that receives the shielded amount of a shield and the change: "sapling",
    /// "orchard", or empty for a transparent send. v4.
    #[serde(default)]
    pub own_pool: String,
    /// Every payment of a multi-recipient send, in output order; empty for a
    /// single-recipient preview. `to` is then the first recipient and `amount` the total.
    /// v2.4.
    #[serde(default)]
    pub recipients: Vec<Payment>,
}

/// One payment of a multi-recipient send (API v2.4).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Payment {
    pub to: String,
    pub amount: Zatoshis,
    /// Memo text, for a Sapling recipient only.
    #[serde(default)]
    pub memo: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SentTransaction {
    pub txid: String,
    pub preview: SendPreview,
}

/// A signed transaction that has not been broadcast (API v2.4). Its inputs are locked in
/// the wallet file, exactly as for a sent one, until it confirms or passes `expiry_height`.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SignedTransaction {
    pub txid: String,
    pub raw_hex: String,
    pub expiry_height: u32,
    pub preview: SendPreview,
}

/// Most recipients in one multi-recipient send. At ZIP-317 rates this stays far below the
/// fee cap.
pub const MAX_RECIPIENTS: usize = 50;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct NodeStatus {
    pub reachable: bool,
    pub chain: Option<String>,
    pub network_matches: bool,
    pub blocks: Option<u32>,
    pub best_block_hash: Option<String>,
    /// zecnerod's time-based estimate (tip / height expected at 75 s blocks).
    /// Information only: it stays below 1.0 whenever blocks come slower than
    /// the target (e.g. while ASERT recovers from a hashrate drop), so it must
    /// never gate anything.
    pub verification_progress: Option<f64>,
    /// Connected peers (`getpeerinfo` on your own node, `/health` on the public node).
    /// zecnerod reports no peer heights.
    #[serde(default)]
    pub peers: Option<u32>,
    /// See [`is_synced`].
    pub synced: bool,
    pub error: Option<String>,
    /// How the node is reached (API v3).
    #[serde(default)]
    pub mode: NodeMode,
    /// The public node's `/health` (API v3).
    #[serde(default)]
    pub health: Option<Health>,
    /// The node refused because of its rate limit (API v3).
    #[serde(default)]
    pub rate_limited: bool,
}

/// Whether the node can be used for sending: reachable, on the wallet's
/// network, reporting a tip, and (except on Regtest, which has no peers)
/// connected to at least one peer. Deliberately not based on
/// `verificationprogress`. zecnerod's `getpeerinfo` has no peer heights,
/// so "not behind its peers" cannot be checked beyond having peers; the
/// wallet itself always scans to the node's tip before a preview.
pub fn is_synced(
    reachable: bool,
    network_matches: bool,
    tip: Option<u32>,
    network: Network,
    peers: Option<u32>,
) -> bool {
    reachable
        && network_matches
        && tip.is_some()
        && (network == Network::Regtest || peers.unwrap_or(0) > 0)
}

/// [`is_synced`] for any node mode: the public node's peer count and its own "synced"
/// come from `/health`; an unknown peer count there is not held against it.
pub fn is_synced_mode(
    mode: NodeMode,
    reachable: bool,
    network_matches: bool,
    tip: Option<u32>,
    network: Network,
    peers: Option<u32>,
    health: Option<&Health>,
) -> bool {
    match mode {
        NodeMode::OwnNode => is_synced(reachable, network_matches, tip, network, peers),
        // A Regtest node never has peers, so it never reports itself synced.
        _ if network == Network::Regtest => reachable && network_matches && tip.is_some(),
        _ => {
            reachable
                && network_matches
                && tip.is_some()
                && health.and_then(|h| h.synced) != Some(false)
                && health.and_then(|h| h.peers).or(peers) != Some(0)
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SyncReport {
    pub tip_height: u32,
    pub new_addresses: u32,
    pub utxos: u32,
    /// The wallet has caught up with the node (API v3).
    #[serde(default)]
    pub done: bool,
    /// Last block scanned for Sapling notes (API v3).
    #[serde(default)]
    pub scanned_height: Option<u32>,
}

struct KeyEntry {
    sk: SecretKey,
    kind: AddressKind,
    index: Option<u32>,
}

impl Drop for KeyEntry {
    fn drop(&mut self) {
        self.sk.non_secure_erase();
    }
}

enum PlanKind {
    Transparent {
        plan: Plan,
        dest: keys::Destination,
        change_index: Option<u32>,
    },
    Shielded(crate::shield::ShieldedPlan),
    Pq {
        plan: tx::pq::Plan,
        dest: keys::Destination,
        change_index: u32,
    },
}

struct PreviewState {
    preview: SendPreview,
    kind: PlanKind,
    created: u64,
    target_height: u32,
}

fn default_coin() -> crate::params::ZcashCoin {
    crate::params::ZcashCoin::Zecnero
}

pub struct Wallet {
    path: PathBuf,
    passphrase: Zeroizing<String>,
    pub(crate) data: WalletData,
    keys: HashMap<String, KeyEntry>,
    /// Spending keys: `None` in a watch-only wallet (API v4.2).
    sapling_keys: Option<crate::sapling::SaplingKeys>,
    orchard_keys: Option<crate::orchard_pool::OrchardKeys>,
    /// Viewing keys: derived from the seed, or the imported key of a watch-only wallet.
    pub(crate) view: crate::viewkey::ViewingKeys,
    progress: std::sync::Arc<crate::sapling::ScanProgress>,
    order: Vec<String>,
    /// What the node said in the last successful sync round.
    node: Option<NodeView>,
    /// The node passed the genesis check (redone after a node change).
    genesis_ok: bool,
    /// Bumped whenever the Sapling state is replaced locally (rescan), so a sync round
    /// that started before cannot overwrite it.
    sapling_gen: u64,
    /// When false, reads and sends use the last sync round instead of syncing first.
    auto_sync: bool,
    /// Look-ahead addresses by (chain, index): derived once per session.
    lookahead: HashMap<(u8, u32), String>,
    /// Session-only opt-in to the Testnet/Regtest unshielded-coinbase exception.
    allow_unshielded_coinbase: bool,
    /// Session-only: treat this Regtest node as shielded-only (its knob is not visible).
    force_shielded_only: bool,
    /// Session-only: treat this Regtest node as Orchard only (its knob is not visible).
    force_orchard_only: bool,
    /// Exclusive lock on `<wallet>.lock`, held while this Wallet exists.
    _lock: std::fs::File,
    previews: HashMap<String, PreviewState>,
    /// Session-only: inputs of one pool that one transaction spends at most; `tx::MAX_INPUTS`
    /// until a node refuses a transaction as too large (`halve_input_cap`).
    input_cap: usize,
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn default_wallet_path(network: Network) -> PathBuf {
    default_wallet_path_for(crate::params::ZcashCoin::Zecnero, network)
}

/// The default wallet file for `coin` on `network`, each coin in its own folder so
/// two coins on the same network never share a path.
pub fn default_wallet_path_for(coin: crate::params::ZcashCoin, network: Network) -> PathBuf {
    let base = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
    let dir = match coin {
        crate::params::ZcashCoin::Zecnero => "zecnero-wallet",
        crate::params::ZcashCoin::Zcash => "zcash-wallet",
    };
    base.join(dir).join(match network {
        Network::Testnet => "testnet.wallet",
        Network::Regtest => "regtest.wallet",
        Network::Mainnet => "mainnet.wallet",
    })
}

impl Wallet {
    // ------------------------------------------------------------------ lifecycle

    pub fn create(
        path: &Path,
        passphrase: &str,
        network: Network,
        rpc: RpcConfig,
    ) -> Result<(Wallet, SeedPhrase)> {
        Self::create_for(crate::params::ZcashCoin::Zecnero, path, passphrase, network, rpc)
    }

    /// As [`Wallet::create`], for any coin of the Zcash family.
    pub fn create_for(
        coin: crate::params::ZcashCoin,
        path: &Path,
        passphrase: &str,
        network: Network,
        rpc: RpcConfig,
    ) -> Result<(Wallet, SeedPhrase)> {
        let (w, seed, _birthday) = Self::create_for_with_birthday(
            coin, path, passphrase, network, rpc, None,
        )?;
        Ok((w, seed))
    }

    /// Coin-aware create that also reports the birthday the wallet was stored
    /// with. `birthday = None` asks the node for the tip (a short read); the
    /// birthday is the tip rounded back to the nearest 1000 so a reorg or a
    /// one-block-stale tip cannot skip the activation block.
    ///
    /// A new wallet **requires** the node tip: if the tip cannot be read this
    /// returns an error instead of silently storing birthday 1 (a full scan
    /// from genesis). Callers that cannot reach a node should either confirm
    /// with the user or pass an explicit `birthday`.
    pub fn create_for_with_birthday(
        coin: crate::params::ZcashCoin,
        path: &Path,
        passphrase: &str,
        network: Network,
        rpc: RpcConfig,
        birthday: Option<u32>,
    ) -> Result<(Wallet, SeedPhrase, u32)> {
        let seed = SeedPhrase::generate();
        let w = Self::init_with(coin, path, passphrase, network, rpc, &seed, birthday)?;
        let b = w.birthday();
        Ok((w, seed, b))
    }

    pub fn restore(
        path: &Path,
        passphrase: &str,
        words: &str,
        network: Network,
        rpc: RpcConfig,
    ) -> Result<Wallet> {
        Self::restore_for(
            crate::params::ZcashCoin::Zecnero,
            path,
            passphrase,
            words,
            network,
            rpc,
        )
    }

    /// As [`Wallet::restore`], for any coin of the Zcash family.
    pub fn restore_for(
        coin: crate::params::ZcashCoin,
        path: &Path,
        passphrase: &str,
        words: &str,
        network: Network,
        rpc: RpcConfig,
    ) -> Result<Wallet> {
        Self::restore_for_with_birthday(coin, path, passphrase, words, network, rpc, None)
    }

    /// Coin-aware restore with an optional birthday height (None = full scan from 1).
    pub fn restore_for_with_birthday(
        coin: crate::params::ZcashCoin,
        path: &Path,
        passphrase: &str,
        words: &str,
        network: Network,
        rpc: RpcConfig,
        birthday: Option<u32>,
    ) -> Result<Wallet> {
        let seed = SeedPhrase::parse(words)?;
        let mut w = Self::init_with(
            coin,
            path,
            passphrase,
            network,
            rpc,
            &seed,
            Some(birthday.unwrap_or(1).max(1)),
        )?;
        // Best effort: the wallet exists even if the node is down; sync() can run later.
        let _ = w.sync();
        Ok(w)
    }

    pub fn validate_seed_phrase(words: &str) -> Result<()> {
        SeedPhrase::parse(words).map(|_| ())
    }

    /// Restore with a Sapling birthday height: shielded scanning starts there (v2.1).
    /// Use the height of the wallet's first transaction or earlier; 1 scans everything.
    pub fn restore_with_birthday(
        path: &Path,
        passphrase: &str,
        words: &str,
        network: Network,
        rpc: RpcConfig,
        birthday: u32,
    ) -> Result<Wallet> {
        Self::restore_for_with_birthday(
            crate::params::ZcashCoin::Zecnero,
            path,
            passphrase,
            words,
            network,
            rpc,
            Some(birthday),
        )
    }

    /// As `restore_with_birthday` (birthday 1 when `None`), without the first sync: the
    /// caller syncs, e.g. on a background thread with progress. No network I/O. API v3.
    pub fn restore_without_sync(
        path: &Path,
        passphrase: &str,
        words: &str,
        network: Network,
        rpc: RpcConfig,
        birthday: Option<u32>,
    ) -> Result<Wallet> {
        let seed = SeedPhrase::parse(words)?;
        Self::init_with(
            crate::params::ZcashCoin::Zecnero,
            path,
            passphrase,
            network,
            rpc,
            &seed,
            Some(birthday.unwrap_or(1).max(1)),
        )
    }

    fn init_with(
        coin: crate::params::ZcashCoin,
        path: &Path,
        passphrase: &str,
        network: Network,
        rpc: RpcConfig,
        seed: &SeedPhrase,
        birthday: Option<u32>,
    ) -> Result<Wallet> {
        check_coin_live(coin, network)?;
        rpc.validate()?;
        if passphrase.is_empty() {
            return Err(WalletError::Internal("passphrase must not be empty".into()));
        }
        ensure_absent(path)?;
        let lock = storage::lock_wallet(path)?;
        ensure_absent(path)?;
        let data = WalletData {
            seed_phrase: seed.phrase().to_string(),
            network,
            coin,
            rpc,
            sync_source: crate::chain::SyncSource::default(),
            sync_indexer_url: None,
            pq_issued_with_consent: false,
            next_external: 1,
            next_internal: 0,
            imported: vec![],
            labels: BTreeMap::new(),
            pending: vec![],
            sapling: None,
            transparent: TransparentState::default(),
            watch_only: None,
            exchange: Default::default(),
        };
        // New wallet: nothing can have been paid to it before the current tip, so scanning
        // starts there — rounded back to the nearest 1000 so a small reorg or a tip read
        // that is one block behind cannot skip the activation block.
        //
        // The tip is REQUIRED for a new wallet (birthday = None): if it cannot be read we
        // fail rather than silently store birthday 1 (a full scan from genesis). The caller
        // offers the user a confirm (use a fixed birthday / full scan) or a cancel instead.
        // Restore: the given birthday, or 1 (full scan).
        let birthday = match birthday {
            Some(b) => b,
            None => {
                let tip = Rpc::new({
                        let mut rpc = data.rpc.clone();
                        rpc.timeout_secs = rpc.timeout_secs.min(10);
                        rpc
                    })
                    .ok()
                    .and_then(|r| r.block_count().ok())
                    .ok_or(WalletError::NodeUnreachable(
                        "could not read the node tip for the wallet birthday; \
                         the wallet was not created"
                            .into(),
                    ))?;
                (tip / 1000) * 1000 // current block rounded backwards to nearest 1000
            }
        };
        let mut data = data;
        data.sapling = Some(crate::sapling::SaplingState::new(birthday));
        let w = Wallet::from_data(path, passphrase, data, lock)?;
        w.save()?;
        Ok(w)
    }

    /// Creates a watch-only wallet from a viewing key (API v4.2): a unified full viewing key
    /// (`nuview...`), a unified incoming viewing key (`nuivk...`) or a Sapling extended full
    /// viewing key (`nxview...`) of this network. The shielded scan starts at `birthday` (the
    /// height of the account's first transaction or earlier; 1 scans everything). No spending
    /// key is ever stored: every send, shield and sign is refused with `WatchOnly`. The file is
    /// encrypted with `passphrase` like any wallet file (format 2). No network I/O; the caller
    /// syncs.
    pub fn import_viewing_key(
        path: &Path,
        passphrase: &str,
        network: Network,
        rpc: RpcConfig,
        key: &str,
        birthday: u32,
    ) -> Result<Wallet> {
        Self::import_viewing_key_for(
            crate::params::ZcashCoin::Zecnero,
            path,
            passphrase,
            network,
            rpc,
            key,
            birthday,
        )
    }

    /// As [`Wallet::import_viewing_key`], for any coin of the Zcash family: the key's
    /// prefixes must be that coin's, and the file's coin is the one given.
    pub fn import_viewing_key_for(
        coin: crate::params::ZcashCoin,
        path: &Path,
        passphrase: &str,
        network: Network,
        rpc: RpcConfig,
        key: &str,
        birthday: u32,
    ) -> Result<Wallet> {
        check_coin_live(coin, network)?;
        rpc.validate()?;
        let decoded = crate::viewkey::decode(coin, network, key)?;
        if passphrase.is_empty() {
            return Err(WalletError::Internal("passphrase must not be empty".into()));
        }
        ensure_absent(path)?;
        let lock = storage::lock_wallet(path)?;
        ensure_absent(path)?;
        let data = WalletData {
            seed_phrase: String::new(),
            network,
            coin,
            rpc,
            sync_source: crate::chain::SyncSource::default(),
            sync_indexer_url: None,
            pq_issued_with_consent: false,
            next_external: 0,
            next_internal: 0,
            imported: vec![],
            labels: BTreeMap::new(),
            pending: vec![],
            sapling: Some(crate::sapling::SaplingState::new(birthday.max(1))),
            transparent: TransparentState::default(),
            watch_only: Some(WatchOnlyData {
                viewing_key: key.trim().to_string(),
                encoding: decoded.encoding.to_string(),
                imported: now(),
            }),
            exchange: Default::default(),
        };
        let w = Wallet::from_data(path, passphrase, data, lock)?;
        w.save()?;
        Ok(w)
    }

    /// This wallet's viewing keys (API v4.2), after checking `passphrase` again as
    /// `reveal_seed` does. A seeded wallet exports its unified full and incoming viewing
    /// keys, its Sapling extended full viewing key and its Sapling-only incoming viewing key;
    /// a watch-only wallet exports what its imported key allows (an incoming one: no full
    /// keys). On a network without Sapling (Mainnet) the unified keys carry only their Orchard
    /// item and there are no Sapling forms (API v4.3). See `viewkey` for what each reveals.
    pub fn export_viewing_keys(
        &self,
        passphrase: &str,
    ) -> Result<crate::viewkey::ViewingKeyExport> {
        if !subtle_eq::ct_eq(passphrase.as_bytes(), self.passphrase.as_bytes()) {
            return Err(WalletError::WrongPassphrase);
        }
        let net = self.data.network;
        #[allow(deprecated)]
        let sapling_extfvk = match (&self.sapling_keys, &self.data.watch_only) {
            _ if !crate::params::CoinPolicy::new(self.data.coin, net).sapling_allowed_at(1) => None,
            (Some(k), _) => Some(crate::viewkey::encode_sapling_extfvk(
                self.data.coin,
                net,
                &k.xsk.to_extended_full_viewing_key(),
            )),
            (None, Some(w)) if w.encoding == "sapling-extfvk" => Some(w.viewing_key.clone()),
            _ => None,
        };
        // An implicit PQ mapping delegates issuance. Before consent, export the
        // original shielded UIVK. A chain with Sapling also needs that fallback
        // because ZIP 273 does not allow Sapling beside PQ in a UIVK.
        let mut export_view = self.view.to_incoming();
        if !self.is_watch_only()
            && (!self.data.pq_issued_with_consent || self.view.sapling_dfvk().is_some())
        {
            export_view.pq_receivers = None;
        }
        Ok(crate::viewkey::ViewingKeyExport {
            network: net,
            ufvk: self.view.encode_ufvk(self.data.coin, net),
            uivk: export_view.encode_uivk(self.data.coin, net)?,
            sapling_extfvk,
            sapling_uivk: self.view.encode_sapling_uivk(self.data.coin, net),
            sapling_ivk: self.view.encode_sapling_ivk(self.data.coin, net),
        })
    }

    pub fn open(path: &Path, passphrase: &str) -> Result<Wallet> {
        let (_, w) = Self::open_checked(path, passphrase, None)?;
        Ok(w)
    }

    /// Opens a wallet file only if it belongs to `coin` (the multi-coin gate: a ZEC tool must
    /// never open a ZMR wallet and vice versa). The coin is read from the authenticated
    /// header and compared with both the requested coin and the copy inside the encrypted
    /// payload; any disagreement refuses the file.
    pub fn open_for(coin: crate::params::ZcashCoin, path: &Path, passphrase: &str) -> Result<Wallet> {
        let (_, w) = Self::open_checked(path, passphrase, Some(coin))?;
        Ok(w)
    }

    /// The wallet's coin.
    pub fn coin(&self) -> crate::params::ZcashCoin {
        self.data.coin
    }

    /// Shared `open` body. `want` is `None` for "whatever the file says" (`open`) and
    /// `Some(coin)` for the verified `open_for`.
    fn open_checked(
        path: &Path,
        passphrase: &str,
        want: Option<crate::params::ZcashCoin>,
    ) -> Result<(crate::params::ZcashCoin, Wallet)> {
        let lock = storage::lock_wallet(path)?;
        let (hdr_coin, net, version, pt) = storage::read_encrypted_full(path, passphrase)?;
        let data: WalletData = serde_json::from_slice(&pt)
            .map_err(|e| WalletError::CorruptWalletFile(e.to_string()))?;
        if data.network != net {
            return Err(WalletError::CorruptWalletFile("network mismatch".into()));
        }
        // The header is AEAD associated data, so `hdr_coin` is authenticated; the copy in
        // the payload is independent. They must agree. (Older files decode the missing
        // field as Zecnero on both sides, so v1/v2 files agree.)
        if data.coin != hdr_coin {
            return Err(WalletError::CorruptWalletFile("coin mismatch".into()));
        }
        if let Some(want) = want {
            if hdr_coin != want {
                return Err(WalletError::WrongCoin {
                    expected: want.to_string(),
                    found: hdr_coin.to_string(),
                });
            }
        }
        check_coin_live(hdr_coin, net)?;
        let mut w = Wallet::from_data(path, passphrase, data, lock)?;
        if version < storage::VERSION {
            w.migrate_from(version)?;
        }
        // A file written with weaker Argon2id settings than the current defaults is re-sealed
        // now, under the current settings. Best effort: the wallet is already open and the
        // file is intact, so a failed write (read-only media, say) leaves it as it was.
        if let Ok(kdf) = storage::file_kdf(path) {
            if storage::kdf_below_current(&kdf) {
                let _ = w.save();
            }
        }
        Ok((hdr_coin, w))
    }

    /// Wallet file v1 (zecnero-wallet 0.2.x) to v2. A v1 file has no Orchard tree in its scan
    /// checkpoints, so the shielded scan starts again from the wallet's birthday: that finds
    /// the Sapling notes again and any Orchard note ever sent to this seed, and builds the
    /// Orchard tree and witnesses. Keys, addresses, labels, imported keys, pending sends and
    /// the transparent state are kept. The v1 file is copied to `<wallet>.v1.bak` first, and
    /// the v2 file is written at once so no v0.2.x wallet can open it and drop Orchard state.
    ///
    /// The `.v1.bak` copy keeps the passphrase that was in force when the migration ran: a
    /// later `change_passphrase` rewrites only the wallet file, never the backup. Delete the
    /// backup once the migrated wallet has been verified if that old passphrase must not
    /// outlive the change.
    fn migrate_from(&mut self, version: u32) -> Result<()> {
        match version {
            // v2 (zecnero-wallet 0.2.x API v4): the Orchard-capable format. It only needs the
            // header bumped to the current version; its checkpoints are already complete.
            2 => return self.save(),
            1 => {}
            v => return Err(WalletError::UnsupportedWalletVersion(v)),
        }
        let mut name = self
            .path
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_default();
        name.push(".v1.bak");
        let bak = self.path.with_file_name(name);
        if !bak.exists() {
            let raw = std::fs::read(&self.path)?;
            storage::atomic_write(&bak, &raw)?;
        }
        let st = self.data.sapling.as_mut().expect("set in from_data");
        let (b, next, cur) = (st.birthday, st.next_diversifier, st.current_diversifier);
        *st = crate::sapling::SaplingState::new(b);
        st.next_diversifier = next;
        st.current_diversifier = cur;
        self.sapling_gen += 1;
        self.save()
    }

    fn from_data(
        path: &Path,
        passphrase: &str,
        mut data: WalletData,
        lock: std::fs::File,
    ) -> Result<Wallet> {
        if data.sapling.is_none() {
            data.sapling = Some(crate::sapling::SaplingState::new(1));
        }
        let (sapling_keys, orchard_keys, view) = match &data.watch_only {
            Some(w) => {
                let d = crate::viewkey::decode(data.coin, data.network, &w.viewing_key)
                    .map_err(|e| WalletError::CorruptWalletFile(format!("watch-only key: {e}")))?;
                (None, None, d.keys)
            }
            None => {
                let seed = SeedPhrase::parse(&data.seed_phrase)?.to_seed();
                let s = crate::sapling::SaplingKeys::from_seed(data.coin, data.network, &seed[..]);
                let o = crate::orchard_pool::OrchardKeys::from_seed(data.coin, data.network, &seed[..])?;
                // ZEC only: the ZIP 333 index-0 post-quantum receiver (Initial restrictions).
                let pq = crate::viewkey::ViewingKeys::seed_pq_receivers(data.coin, data.network, &seed[..])?;
                // A network without Sapling (Mainnet) scans, exports and makes addresses with
                // the Orchard key only. The Sapling spending key is still derived: the builder
                // takes it for its outgoing viewing keys, and it never pays or receives there.
                let view = if crate::params::CoinPolicy::new(data.coin, data.network).sapling_allowed_at(1) {
                    crate::viewkey::ViewingKeys::full_with_pq(s.dfvk.clone(), o.fvk.clone(), pq)
                } else {
                    crate::viewkey::ViewingKeys::orchard_only_with_pq(o.fvk.clone(), pq)
                };
                (Some(s), Some(o), view)
            }
        };
        let mut w = Wallet {
            path: path.to_path_buf(),
            passphrase: Zeroizing::new(passphrase.to_string()),
            data,
            keys: HashMap::new(),
            sapling_keys,
            orchard_keys,
            view,
            progress: Default::default(),
            order: vec![],
            node: None,
            genesis_ok: false,
            sapling_gen: 0,
            auto_sync: true,
            lookahead: HashMap::new(),
            allow_unshielded_coinbase: false,
            force_shielded_only: false,
            force_orchard_only: false,
            _lock: lock,
            previews: HashMap::new(),
            input_cap: tx::MAX_INPUTS,
        };
        w.rebuild_keys()?;
        Ok(w)
    }

    fn seed(&self) -> Result<Zeroizing<[u8; 64]>> {
        self.require_spend("this needs the seed")?;
        Ok(SeedPhrase::parse(&self.data.seed_phrase)?.to_seed())
    }

    /// Whether this is a watch-only wallet (API v4.2): it has viewing keys and no seed, so it
    /// scans, shows notes, balances and history, and refuses every send, shield and sign.
    pub fn is_watch_only(&self) -> bool {
        self.data.watch_only.is_some()
    }

    /// What this wallet can see (API v4.2): `Full` for a seeded wallet or one watching a full
    /// viewing key, `Incoming` for one watching an incoming viewing key (no spends, no change,
    /// no outgoing payments).
    pub fn view_scope(&self) -> crate::viewkey::ViewScope {
        self.view.scope()
    }

    /// `WatchOnly` for a watch-only wallet.
    pub(crate) fn require_spend(&self, what: &str) -> Result<()> {
        if self.is_watch_only() {
            return Err(WalletError::WatchOnly(format!(
                "{what}, and this wallet has only a viewing key. It can show deposits and balances but never \
                 spend; send from the wallet that holds the seed."
            )));
        }
        Ok(())
    }

    fn rebuild_keys(&mut self) -> Result<()> {
        self.keys.clear();
        self.order.clear();
        if self.is_watch_only() {
            return Ok(());
        }
        let seed = self.seed()?;
        let net = self.data.network;
        for (chain, n, kind) in [
            (
                Chain::External,
                self.data.next_external,
                AddressKind::Receive,
            ),
            (
                Chain::Internal,
                self.data.next_internal,
                AddressKind::Change,
            ),
        ] {
            for i in 0..n {
                let sk = keys::derive_secret(self.data.coin, net, &seed[..], chain, i)?;
                self.insert_key(sk, kind, Some(i));
            }
        }
        let imported: Vec<(String, String)> = self
            .data
            .imported
            .iter()
            .map(|k| (k.secret_hex.clone(), k.address.clone()))
            .collect();
        for (hexs, addr) in imported {
            let mut b = Zeroizing::new(
                hex::decode(&hexs)
                    .map_err(|_| WalletError::CorruptWalletFile("imported key".into()))?,
            );
            // File data: refuse a wrong length instead of panicking in copy_from_slice.
            if b.len() != 32 {
                return Err(WalletError::CorruptWalletFile("imported key".into()));
            }
            let mut kb = Zeroizing::new([0u8; 32]);
            kb.copy_from_slice(&b);
            let sk = SecretKey::from_secret_bytes(*kb)
                .map_err(|_| WalletError::CorruptWalletFile("imported key".into()))?;
            b.zeroize();
            let mut hexs = hexs;
            hexs.zeroize();
            if keys::address_of(self.data.coin, net, &sk) != addr {
                return Err(WalletError::CorruptWalletFile(
                    "imported key/address mismatch".into(),
                ));
            }
            self.insert_key(sk, AddressKind::Imported, None);
        }
        Ok(())
    }

    fn insert_key(&mut self, mut sk: SecretKey, kind: AddressKind, index: Option<u32>) -> String {
        let addr = keys::address_of(self.data.coin, self.data.network, &sk);
        if self.keys.contains_key(&addr) {
            // Not stored: erase the duplicate before it is dropped.
            sk.non_secure_erase();
        } else {
            self.order.push(addr.clone());
            self.keys.insert(addr.clone(), KeyEntry { sk, kind, index });
        }
        addr
    }

    pub(crate) fn save(&self) -> Result<()> {
        let pt = Zeroizing::new(
            serde_json::to_vec(&self.data).map_err(|e| WalletError::Internal(e.to_string()))?,
        );
        storage::write_encrypted_for(&self.path, self.data.coin, self.data.network, &self.passphrase, &pt)
    }

    pub fn verify_seed(&self, words: &str) -> bool {
        if self.is_watch_only() {
            return false;
        }
        match SeedPhrase::parse(words) {
            Ok(s) => {
                use subtle_eq::ct_eq;
                ct_eq(s.phrase().as_bytes(), self.data.seed_phrase.as_bytes())
            }
            Err(_) => false,
        }
    }

    /// True when `passphrase` is this wallet's passphrase. The check runs the wallet
    /// file's Argon2id KDF and AEAD open, not a compare against the passphrase copy held
    /// in memory, so every guess costs the full KDF.
    pub fn verify_passphrase(&self, passphrase: &str) -> Result<bool> {
        storage::verify_passphrase(&self.path, passphrase)
    }

    pub fn reveal_seed(&self, passphrase: &str) -> Result<SeedPhrase> {
        if !self.verify_passphrase(passphrase)? {
            return Err(WalletError::WrongPassphrase);
        }
        self.require_spend("there is no seed to show")?;
        SeedPhrase::parse(&self.data.seed_phrase)
    }

    pub fn change_passphrase(&mut self, old: &str, new: &str) -> Result<()> {
        if !subtle_eq::ct_eq(old.as_bytes(), self.passphrase.as_bytes()) {
            return Err(WalletError::WrongPassphrase);
        }
        if new.is_empty() {
            return Err(WalletError::Internal("passphrase must not be empty".into()));
        }
        let prev = std::mem::replace(&mut self.passphrase, Zeroizing::new(new.to_string()));
        if let Err(e) = self.save() {
            // The file still has the old passphrase: later saves of this session must keep it.
            self.passphrase = prev;
            return Err(e);
        }
        Ok(())
    }

    pub fn network(&self) -> Network {
        self.data.network
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    // ------------------------------------------------------------------ settings

    pub fn rpc_config(&self) -> &RpcConfig {
        &self.data.rpc
    }

    pub fn set_rpc_config(&mut self, rpc: RpcConfig) -> Result<()> {
        rpc.validate()?;
        let old = std::mem::replace(&mut self.data.rpc, rpc);
        if let Err(e) = self.save() {
            // The file still records the old node: keep memory matching it.
            self.data.rpc = old;
            return Err(e);
        }
        if self.data.rpc != old {
            self.node = None;
            self.genesis_ok = false;
        }
        Ok(())
    }

    /// Where the Sapling scan reads blocks from. `Lightwalletd` is the Qevranta indexer, which
    /// is offered for Zecnero Mainnet only while it is experimental. The node stays the
    /// authority for the tip, the branch check and sending either way. Saved with the wallet;
    /// on refusal or a failed save nothing changes.
    pub fn set_sync_source(&mut self, source: crate::chain::SyncSource) -> Result<()> {
        if source == crate::chain::SyncSource::Lightwalletd {
            if crate::chain::default_indexer_url(self.data.coin, self.data.network).is_none() {
                return Err(WalletError::Internal(format!(
                    "no indexer is hosted for {:?} on {:?}",
                    self.data.coin, self.data.network
                )));
            }
            // Selected only when the indexer is reachable, in step with the node, and on
            // the wallet's chain. The node's tip is read here, so a dead node also refuses.
            let rpc = crate::rpc::Rpc::new(self.data.rpc.clone())?;
            let node_tip = rpc.block_count()?;
            let indexer = crate::chain::LightwalletdSource::for_configured(
                self.data.sync_indexer_url.as_deref(),
                self.data.rpc.socks_proxy_url.as_deref(),
                self.data.coin,
                self.data.network,
            )?;
            let problems = indexer.health(node_tip);
            if !problems.is_empty() {
                return Err(WalletError::Internal(format!(
                    "the indexer is not usable: {}",
                    problems.join("; ")
                )));
            }
        }
        let old = std::mem::replace(&mut self.data.sync_source, source);
        if let Err(e) = self.save() {
            // The file still records the old source: keep memory matching it.
            self.data.sync_source = old;
            return Err(e);
        }
        Ok(())
    }

    pub fn sync_source(&self) -> crate::chain::SyncSource {
        self.data.sync_source
    }

    /// The user's own indexer address, or `None` for the hosted one. Checked with
    /// [`crate::chain::validate_custom_indexer`] before anything changes, and saved with the
    /// wallet; on refusal or a failed save nothing changes. Takes effect at the next sync.
    pub fn set_sync_indexer_url(&mut self, url: Option<&str>) -> Result<()> {
        let checked = match url {
            Some(u) => Some(crate::chain::validate_custom_indexer(u)?),
            None => None,
        };
        let old = std::mem::replace(&mut self.data.sync_indexer_url, checked.clone());
        if let Err(e) = self.save() {
            // The file still records the old address: keep memory matching it.
            self.data.sync_indexer_url = old;
            return Err(e);
        }
        Ok(())
    }

    pub fn sync_indexer_url(&self) -> Option<&str> {
        self.data.sync_indexer_url.as_deref()
    }

    // ------------------------------------------------------------------ mempool

    /// What the mempool's unmined transactions pay this wallet, read from the indexer.
    ///
    /// Transient by design: nothing is saved, the balance and the history do not include it,
    /// and the exchange figures keep counting only mined payments. An unmined transaction can
    /// be replaced or never be mined, so a payment is only reported here while it waits.
    ///
    /// Only the indexer path can answer (the node's RPC has no mempool stream this wallet
    /// uses); with the node as the source the list is empty. A transaction already in the
    /// scan's state (mined while the mempool still held it) is left out. The stream and the
    /// transcription are bounded, so a server that floods it costs at most one window.
    pub fn pending_incoming(&self) -> Result<Vec<crate::mempool::PendingIncoming>> {
        if self.data.sync_source != crate::chain::SyncSource::Lightwalletd {
            return Ok(vec![]);
        }
        let indexer = crate::chain::LightwalletdSource::for_configured(
            self.data.sync_indexer_url.as_deref(),
            self.data.rpc.socks_proxy_url.as_deref(),
            self.data.coin,
            self.data.network,
        )?;
        let tip = indexer.tip()?;
        let branch = crate::params::branch_id_for(self.data.coin, self.data.network, tip);
        let raw = indexer.mempool_snapshot()?;
        let mut ours = crate::mempool::pending_incoming_all(
            &self.view,
            self.data.coin,
            self.data.network,
            branch,
            &raw,
        );
        // A payment that is already in the scan's state is not pending any more.
        if let Some(st) = &self.data.sapling {
            ours.retain(|p| !st.txs.contains_key(&p.txid));
        }
        Ok(ours)
    }

    /// One transaction by its txid, read from the indexer, for a show-transaction screen.
    ///
    /// Shows what the transaction pays this wallet (pool, value, address, memo) and the height
    /// the indexer reports (`None` while unmined). The bytes are checked against the txid
    /// asked for ([`LightwalletdSource::transaction`]). Read-only: nothing is saved. Only the
    /// indexer path can answer; with the node as the source this is refused.
    pub fn show_transaction(&self, txid: &str) -> Result<ShownTransaction> {
        if self.data.sync_source != crate::chain::SyncSource::Lightwalletd {
            return Err(WalletError::Internal(
                "transactions are shown from the indexer: turn on the indexer in settings".into(),
            ));
        }
        let indexer = crate::chain::LightwalletdSource::for_configured(
            self.data.sync_indexer_url.as_deref(),
            self.data.rpc.socks_proxy_url.as_deref(),
            self.data.coin,
            self.data.network,
        )?;
        let (height, branch, raw) = indexer.transaction(txid)?;
        let incoming = crate::mempool::pending_incoming(
            &self.view,
            self.data.coin,
            self.data.network,
            branch,
            &raw,
        )?;
        Ok(ShownTransaction {
            txid: txid.trim().to_ascii_lowercase(),
            height,
            size: raw.len(),
            incoming,
        })
    }

    /// With auto-sync on (the default), `balance`, `history`, the previews and
    /// `confirm_send` sync with the node first. A caller that runs its own sync rounds
    /// (`begin_sync` / `SyncJob::run` / `finish_sync`, e.g. on a background thread) turns
    /// it off; those calls then use the last round and never touch the network. API v3.
    pub fn set_auto_sync(&mut self, on: bool) {
        self.auto_sync = on;
    }

    fn sync_if_auto(&mut self) -> Result<()> {
        if self.auto_sync {
            self.sync()?;
        }
        Ok(())
    }

    /// Opt in to spending mature transparent coinbase into transparent outputs, for this
    /// session only (never saved). Mainnet consensus forbids this (Zcash §7.1.2), so it is
    /// off by default on every network and mined coins must be shielded first. Zecnero's
    /// Testnet (zecnerod 19a186671) and a Regtest node configured with
    /// `should_allow_unshielded_coinbase_spends = true` accept it. Mainnet refuses the
    /// opt-in. (API v2.)
    pub fn set_allow_unshielded_coinbase(&mut self, on: bool) -> Result<()> {
        if on && self.data.network == Network::Mainnet {
            return Err(WalletError::Internal(
                "Mainnet consensus requires mined coins to be shielded first; the unshielded-coinbase exception is Testnet/Regtest only".into(),
            ));
        }
        self.allow_unshielded_coinbase = on;
        Ok(())
    }

    /// Treat the network as shielded-only now (API v3.2), for a Regtest node run with
    /// `transparent_outputs_only_in_coinbase = true`, whose setting the wallet cannot see.
    /// Session only. `false` returns to the network's own rule (`Network::shielded_only_at`),
    /// which this cannot relax.
    pub fn set_shielded_only(&mut self, on: bool) -> Result<()> {
        self.force_shielded_only = on;
        Ok(())
    }

    /// This wallet's per-coin policy constants (transaction version, expiry, coinbase
    /// maturity, and the coin's own pool rules).
    fn policy(&self) -> crate::params::CoinPolicy {
        crate::params::CoinPolicy::new(self.data.coin, self.data.network)
    }

    /// Whether a payment built now is shielded-only (API v3.2): true on Mainnet, on the
    /// Testnet once the next block is at or above `params::TESTNET_SHIELDED_ONLY_HEIGHT`, and
    /// on Regtest with `set_shielded_only(true)`. Then every transparent recipient (sends,
    /// sweeps, multi-recipient payouts, z->t) is refused with `ShieldedOnly`, and transparent
    /// funds move only into shielded outputs (a shield, or a send to a Sapling address with
    /// Sapling change). Before activation a transparent payment's expiry is capped below the
    /// activation height (`params::expiry_for`), so it cannot be mined under the new rule.
    pub fn shielded_only(&self) -> bool {
        self.force_shielded_only || self.policy().shielded_only_at(self.chain_tip() + 1)
    }

    /// Treat this Regtest node as Orchard only now (API v4.3), for a node run with
    /// `orchard_only = true`, whose setting the wallet cannot see: Mainnet's rule, so a
    /// Regtest wallet behaves as a Mainnet one. Session only. Refused on Mainnet and the
    /// Testnet, which follow their own rule.
    pub fn set_orchard_only(&mut self, on: bool) -> Result<()> {
        if self.data.network != Network::Regtest {
            return Err(WalletError::Internal(
                "set_orchard_only is for Regtest; Mainnet and the Testnet follow their own rule"
                    .into(),
            ));
        }
        self.force_orchard_only = on;
        Ok(())
    }

    /// Whether a payment built now may use Sapling (API v4.3; a height gate since v4.4): never
    /// on Mainnet, which is Orchard only from height 1; on the Testnet while the next block is
    /// below NU2 (`params::TESTNET_NU2_HEIGHT`); on Regtest below the node's NU2 height, and
    /// not at all with `set_orchard_only(true)`. Where it may not, a Sapling address and a
    /// unified address without an Orchard receiver are refused with `OrchardOnly`, shields and
    /// change go to Orchard, Sapling notes are not spent (the balance shows them as
    /// `sapling_frozen`), unified addresses carry only an Orchard receiver and
    /// `sapling_address` is refused.
    pub fn sapling_allowed(&self) -> bool {
        !self.force_orchard_only && self.policy().sapling_allowed_at(self.chain_tip() + 1)
    }

    /// The first block from which this wallet's network is Orchard only, when it is still
    /// ahead (the Testnet before NU2, a Regtest node with NU2): until then Sapling notes can
    /// be spent, and `preview_move_to_orchard` moves them. `None` once it is reached, where
    /// there is none, and on Mainnet. API v4.4.
    pub fn orchard_only_ahead(&self) -> Option<u32> {
        if !self.sapling_allowed() {
            return None;
        }
        self.policy()
            .orchard_only_height()
            .filter(|h| *h > self.chain_tip() + 1)
    }

    /// " from block H (NU2)" where the network became Orchard only at an upgrade, for messages.
    fn orchard_only_since(&self) -> String {
        match self.policy().orchard_only_height() {
            Some(h) if h > 1 && !self.force_orchard_only => format!(" from block {h} (NU2)"),
            _ => String::new(),
        }
    }

    /// Where change goes when the payment does not decide it: Sapling only while the network
    /// allows Sapling and has no Orchard-only height ahead, so that no new Sapling note is
    /// made that would be frozen at NU2. Before NU1 change cannot go to Orchard.
    fn sapling_change(&self) -> bool {
        self.sapling_allowed()
            && (!self.orchard_active() || self.policy().orchard_only_height().is_none())
    }

    /// The coin's display name, for messages.
    pub(crate) fn coin_name(&self) -> &'static str {
        match self.data.coin {
            crate::params::ZcashCoin::Zecnero => "Zecnero",
            crate::params::ZcashCoin::Zcash => "Zcash",
        }
    }

    /// The unified address prefix of this wallet's network, for messages.
    fn unified_hint(&self) -> &'static str {
        match (self.data.coin, self.data.network) {
            (crate::params::ZcashCoin::Zcash, Network::Mainnet) => "u1...",
            (crate::params::ZcashCoin::Zcash, _) => "utest1...",
            (_, Network::Mainnet) => "nu1...",
            (_, Network::Testnet) => "nutest1...",
            (_, Network::Regtest) => "nuregtest1...",
        }
    }

    fn refuse_sapling_recipient(&self, to: &str) -> WalletError {
        WalletError::OrchardOnly(format!(
            "{to} has no Orchard receiver. {} {} is Orchard only{}: no transaction can pay a Sapling address. Ask \
             for a unified address ({}) instead.",
            self.coin_name(),
            self.data.network,
            self.orchard_only_since(),
            self.unified_hint()
        ))
    }

    fn refuse_sapling_shield(&self) -> WalletError {
        WalletError::OrchardOnly(format!(
            "{} {} is Orchard only{}: mined coins are shielded into Orchard (shield without --pool)",
            self.coin_name(),
            self.data.network,
            self.orchard_only_since()
        ))
    }

    /// Mined coinbase that is not mature yet (API v4.3): its total and the first block in
    /// which some of it can be shielded (`COINBASE_MATURITY` blocks after it was mined).
    /// `None` when nothing is immature. From the last sync, no node needed.
    pub fn immature_coinbase(&self) -> Option<(Zatoshis, u32)> {
        let target = self.data.transparent.height + 1;
        let immature: Vec<&StoredUtxo> = self
            .data
            .transparent
            .utxos
            .iter()
            .filter(|u| u.coinbase && target.saturating_sub(u.node.height) < self.policy().coinbase_maturity())
            .collect();
        let first = immature
            .iter()
            .map(|u| u.node.height + self.policy().coinbase_maturity())
            .min()?;
        Some((immature.iter().map(|u| u.node.satoshis).sum(), first))
    }

    /// Whether a payment built now may use Orchard (API v4.0): from NU1 on every network
    /// (`Network::orchard_at` for the next block). Before NU1 the wallet builds no Orchard
    /// bundle: `preview_shield_to(Pool::Orchard)` shields to Sapling, a unified address is paid
    /// through its Sapling receiver (refused when it has none), change stays in Sapling and
    /// Orchard notes are not spent. So a 0.3 wallet installed before NU1 is safe on the
    /// Testnet, whose older nodes still map the Genesis branch to the pre-NU6.2 circuit.
    pub fn orchard_active(&self) -> bool {
        self.policy().orchard_at(self.chain_tip() + 1)
    }

    /// Whether a payment built now may use the Ironwood pool: from NU6.3 (ZIP 258), when
    /// the pool is created and the Orchard pool becomes spend-only.
    pub fn ironwood_active(&self) -> bool {
        self.policy().ironwood_at(self.chain_tip() + 1)
    }

    fn refuse_orchard_before_nu1(&self, what: &str) -> WalletError {
        let at = match self.data.network.nu1_height() {
            Some(h) => format!("block {h}"),
            None => "NU1, which this Regtest node does not schedule".into(),
        };
        WalletError::Refused(format!(
            "{what}: Orchard payments start at {at} (the network upgrade NU1). Until then pay a Sapling address, \
             or a unified address that has a Sapling receiver."
        ))
    }

    /// Before NU1 (`orchard_active` false) a unified address's Orchard receiver is not paid:
    /// its Sapling receiver is, with the same memo, or the payment is refused when it has none.
    fn gate_orchard_recipient(
        &self,
        r: crate::shield::Recipient,
    ) -> Result<crate::shield::Recipient> {
        match r {
            crate::shield::Recipient::Orchard { address, .. }
                if !self.orchard_active() && !self.sapling_allowed() =>
            {
                Err(self.refuse_orchard_before_nu1(&address))
            }
            crate::shield::Recipient::Orchard { address, memo_hex } if !self.orchard_active() => {
                let ua = crate::orchard_pool::decode_unified(self.data.coin, self.data.network, &address)?
                    .ok_or_else(|| {
                        WalletError::InvalidAddress(format!("{address} is not a unified address"))
                    })?;
                match ua.sapling {
                    Some(sa) => Ok(crate::shield::Recipient::Sapling {
                        address: crate::sapling::encode_address(self.data.coin, self.data.network, &sa),
                        memo_hex,
                    }),
                    None => Err(self.refuse_orchard_before_nu1(&address)),
                }
            }
            r => Ok(r),
        }
    }

    /// Orchard notes a payment built now may spend: none before NU1.
    fn orchard_notes_now(&self) -> Vec<crate::orchard_pool::OrchardNoteRec> {
        if self.orchard_active() {
            self.spendable_orchard_notes()
        } else {
            vec![]
        }
    }

    /// Ironwood notes a payment built now may spend: none before NU6.3, when the Ironwood
    /// pool is created.
    fn ironwood_notes_now(&self) -> Vec<crate::orchard_pool::OrchardNoteRec> {
        if self.ironwood_active() {
            self.spendable_ironwood_notes()
        } else {
            vec![]
        }
    }

    /// The expiry height for a transaction built for `target`, or `ShieldedOnly` when it has
    /// transparent outputs and the rule is active.
    fn expiry_for(&self, target: u32, transparent_outputs: bool) -> Result<u32> {
        if transparent_outputs && self.force_shielded_only {
            return Err(self.refuse_transparent_recipient("this payment"));
        }
        self.policy().expiry_for(target, transparent_outputs)
            .ok_or_else(|| self.refuse_transparent_recipient("this payment"))
    }

    /// `expiry_for` for a shielded plan, capped below the Orchard-only height when it spends or
    /// creates a Sapling note (`params::sapling_expiry`), or refused from that height.
    fn shielded_expiry_for(&self, target: u32, plan: &crate::shield::ShieldedPlan) -> Result<u32> {
        let expiry = self.expiry_for(target, plan_has_t_out(plan))?;
        if !plan_uses_sapling(plan) {
            return Ok(expiry);
        }
        self.policy().sapling_expiry(target, expiry).ok_or_else(|| {
            WalletError::OrchardOnly(format!(
                "this payment spends or creates a Sapling note, and {} {} is Orchard only{}; preview it again",
                self.coin_name(),
                self.data.network,
                self.orchard_only_since()
            ))
        })
    }

    fn refuse_transparent_recipient(&self, to: &str) -> WalletError {
        let (t, z) = match self.data.network {
            Network::Mainnet => ("N1...", "a unified address (nu1...)"),
            Network::Testnet => (
                "nm...",
                "a unified (nutest1...) or Sapling (ntestsapling1...) address",
            ),
            Network::Regtest => (
                "nm...",
                "a unified (nuregtest1...) or Sapling (nregtestsapling1...) address",
            ),
        };
        let z = if self.sapling_allowed() {
            z.to_string()
        } else {
            format!("a unified address ({})", self.unified_hint())
        };
        WalletError::ShieldedOnly(format!(
            "{to} is a transparent address. Zecnero payments are shielded: transparent addresses ({t}) only receive mined \
             coins. Pay {z} instead. To spend mined coins, shield them first."
        ))
    }

    /// Deprecated v1 name for `set_allow_unshielded_coinbase`. It is now session-only
    /// and allowed on Testnet as well as Regtest.
    pub fn set_regtest_coinbase_spendable(&mut self, on: bool) -> Result<()> {
        self.set_allow_unshielded_coinbase(on)
    }

    pub fn node_status(&self) -> NodeStatus {
        node_status_for(self.data.coin, &self.data.rpc, self.data.network)
    }

    /// The node as of the last successful sync round, without asking it. API v3.
    pub fn last_node_view(&self) -> Option<&NodeView> {
        self.node.as_ref()
    }

    /// The scan birthday (the height scanning starts from). API v3.
    pub fn birthday(&self) -> u32 {
        self.data
            .sapling
            .as_ref()
            .map(|s| s.birthday)
            .unwrap_or(1)
    }

    /// How far the wallet has got, without asking the node. API v3.
    pub fn sync_state(&self) -> WalletSyncState {
        let st = self.data.sapling.as_ref();
        let scanned = st.and_then(|s| s.scanned_height());
        let t = self.data.transparent.height;
        let node_tip = self.node.as_ref().map(|n| n.tip);
        WalletSyncState {
            birthday: st.map(|s| s.birthday).unwrap_or(1),
            scanned_height: scanned,
            transparent_height: t,
            node_tip,
            caught_up: node_tip.is_some_and(|n| scanned == Some(n) && t == n),
        }
    }

    /// The send gate (see [`sync::send_gate`]) for the last sync round. API v3.
    pub fn check_send_gate(&self) -> Result<()> {
        sync::send_gate(
            self.data.network,
            self.data.rpc.mode,
            &self.sync_state(),
            self.node.as_ref(),
            now(),
        )
    }

    // ------------------------------------------------------------------ addresses

    pub fn addresses(&self) -> Vec<AddressInfo> {
        self.order.iter().map(|a| self.info(a)).collect()
    }

    fn info(&self, a: &str) -> AddressInfo {
        let k = &self.keys[a];
        let net = self.data.network;
        let label = self.data.labels.get(a).cloned().or_else(|| {
            self.data
                .imported
                .iter()
                .find(|i| i.address == a)
                .and_then(|i| i.label.clone())
        });
        AddressInfo {
            address: a.to_string(),
            kind: k.kind,
            index: k.index,
            path: k.index.map(|i| {
                keys::derivation_path(
                    self.data.coin,
                    net,
                    if k.kind == AddressKind::Change {
                        Chain::Internal
                    } else {
                        Chain::External
                    },
                    i,
                )
            }),
            label,
        }
    }

    fn all_addresses(&self) -> Vec<String> {
        self.order.clone()
    }

    fn derive_next(&mut self, chain: Chain) -> Result<(u32, String)> {
        let seed = self.seed()?;
        let (i, kind) = match chain {
            Chain::External => (self.data.next_external, AddressKind::Receive),
            Chain::Internal => (self.data.next_internal, AddressKind::Change),
        };
        let sk = keys::derive_secret(self.data.coin, self.data.network, &seed[..], chain, i)?;
        let addr = self.insert_key(sk, kind, Some(i));
        match chain {
            Chain::External => self.data.next_external += 1,
            Chain::Internal => self.data.next_internal += 1,
        }
        Ok((i, addr))
    }

    pub fn new_receive_address(&mut self) -> Result<AddressInfo> {
        let (_, a) = self.derive_next(Chain::External)?;
        self.save()?;
        Ok(self.info(&a))
    }

    /// First receive address with no known transaction, from local data only (no node
    /// needed). If every receive address has been used, a new one is derived and saved.
    /// Before the first sync every address counts as unused. API v3: no longer asks the node.
    pub fn receive_address(&mut self) -> Result<AddressInfo> {
        let used = self.used_addresses();
        let first = self
            .order
            .iter()
            .find(|a| self.keys[*a].kind == AddressKind::Receive && !used.contains(*a))
            .cloned();
        match first {
            Some(a) => Ok(self.info(&a)),
            None => self.new_receive_address(),
        }
    }

    /// The current receive addresses without any change: the transparent one `receive_address`
    /// would return (or the newest if all are used) and the Sapling one, or the unified one on
    /// a network without Sapling (API v4.3). Never saves, never touches the node. API v3.
    pub fn current_addresses(&self) -> Result<(AddressInfo, AddressInfo)> {
        self.require_spend("a watch-only wallet has no transparent addresses")?;
        let used = self.used_addresses();
        let receive: Vec<&String> = self
            .order
            .iter()
            .filter(|a| self.keys[*a].kind == AddressKind::Receive)
            .collect();
        // Same choice as `receive_address`, which is the address the non-sync path hands out:
        // the first unused one. When every one is used, `receive_address` derives a new one, so
        // this returns the newest used one as the stand-in (nothing is derived or saved here).
        let t = receive
            .iter()
            .find(|a| !used.contains(**a))
            .or(receive.last())
            // A wallet is created with a receive address, and only the keys it holds are kept.
            .expect("at least one receive address");
        let shielded = if self.sapling_allowed() {
            self.sapling_address()?
        } else {
            self.unified_address()?
        };
        Ok((self.info(t), shielded))
    }

    fn used_addresses(&self) -> HashSet<String> {
        let t = &self.data.transparent;
        t.txs
            .values()
            .flat_map(|x| x.outputs.iter().filter_map(|(_, a)| a.clone()))
            .chain(t.utxos.iter().map(|u| u.node.address.clone()))
            .collect()
    }

    pub fn import_wif(&mut self, wif: &str, label: Option<String>) -> Result<AddressInfo> {
        self.require_spend("importing a private key")?;
        let sk = keys::parse_wif(self.data.coin, self.data.network, wif)?;
        let addr = keys::address_of(self.data.coin, self.data.network, &sk);
        if self.keys.contains_key(&addr) {
            return Ok(self.info(&addr));
        }
        self.data.imported.push(ImportedKey {
            secret_hex: hex::encode(sk.secret_bytes()),
            address: addr.clone(),
            label,
        });
        self.insert_key(sk, AddressKind::Imported, None);
        self.save()?;
        Ok(self.info(&addr))
    }

    // ------------------------------------------------------------------ sync

    /// Step 1 of a sync round (see the `sync` module): copies what the round needs. Local
    /// and quick. API v3.
    pub fn begin_sync(&mut self) -> Result<SyncJob> {
        self.data.rpc.validate()?;
        let seed = if self.is_watch_only() {
            None
        } else {
            Some(self.seed()?)
        };
        let mut lookahead = vec![];
        for (chain, tag) in [(Chain::External, 0u8), (Chain::Internal, 1u8)] {
            // A watch-only wallet has no transparent keys.
            let Some(seed) = &seed else { break };
            let start = match chain {
                Chain::External => self.data.next_external,
                Chain::Internal => self.data.next_internal,
            };
            for i in start..start + GAP_LIMIT {
                let a = match self.lookahead.get(&(tag, i)) {
                    Some(a) => a.clone(),
                    None => {
                        let a = keys::address_of(
                            self.data.coin,
                            self.data.network,
                            &keys::derive_secret(
                                self.data.coin,
                                self.data.network,
                                &seed[..],
                                chain,
                                i,
                            )?,
                        );
                        self.lookahead.insert((tag, i), a.clone());
                        a
                    }
                };
                lookahead.push((chain, i, a));
            }
        }
        let t = &self.data.transparent;
        Ok(SyncJob {
            coin: self.data.coin,
            network: self.data.network,
            rpc: self.data.rpc.clone(),
            sync_source: self.data.sync_source,
            sync_indexer_url: self.data.sync_indexer_url.clone(),
            check_genesis: !self.genesis_ok,
            known: self.all_addresses(),
            lookahead,
            stored: t.txs.iter().map(|(k, v)| (k.clone(), v.height)).collect(),
            pending: self
                .data
                .pending
                .iter()
                .map(|p| (p.txid.clone(), p.raw_hex.clone(), p.expiry_height))
                .collect(),
            sapling: self
                .data
                .sapling
                .clone()
                .unwrap_or_else(|| crate::sapling::SaplingState::new(1)),
            sapling_gen: self.sapling_gen,
            keys: self.view.clone(),
            progress: self.progress.clone(),
        })
    }

    /// Step 3 of a sync round: applies what `SyncJob::run` fetched and saves. Local and
    /// quick. Results of a round started before a rescan or a node change are dropped.
    /// API v3.
    pub fn finish_sync(&mut self, out: SyncOutcome) -> Result<SyncReport> {
        if out.rpc != self.data.rpc || out.sync_source != self.data.sync_source {
            return Err(WalletError::Internal(
                "the node settings changed during the sync; sync again".into(),
            ));
        }
        let probe = out.probe?;
        let tip = probe.view.tip;
        self.genesis_ok = true;
        self.node = Some(probe.view);
        let mut changed = false;
        let mut new_addresses = 0;
        let mut first_err: Option<WalletError> = None;
        let mut more = false;

        match out.transparent {
            // As for the scan: a node more than a reorg behind is lagging; keep what we have.
            Some(Ok(t)) if t.tip + crate::sapling::REORG_DEPTH < self.data.transparent.height => {
                first_err = Some(WalletError::NotSynced(format!(
                    "the node is at block {}, more than {} blocks behind this wallet (block {})",
                    t.tip,
                    crate::sapling::REORG_DEPTH,
                    self.data.transparent.height
                )));
            }
            Some(Ok(t)) => {
                // Gap limit: derive up to the highest used look-ahead index of each chain.
                for chain in [Chain::External, Chain::Internal] {
                    if let Some(m) = t
                        .used
                        .iter()
                        .filter(|(c, _)| *c == chain)
                        .map(|(_, i)| *i)
                        .max()
                    {
                        while match chain {
                            Chain::External => self.data.next_external,
                            Chain::Internal => self.data.next_internal,
                        } <= m
                        {
                            self.derive_next(chain)?;
                            new_addresses += 1;
                        }
                        // Their transactions are fetched in the next round.
                        more = true;
                    }
                }
                let mut txs = std::mem::take(&mut self.data.transparent.txs);
                for i in t.fetched {
                    txs.insert(i.txid.clone(), i);
                }
                let listed: HashSet<&String> = t.txids.iter().collect();
                txs.retain(|k, _| listed.contains(k));
                let mut utxos = Vec::with_capacity(t.utxos.len());
                for u in t.utxos {
                    // A caching node may list coins from a block newer than the tip it
                    // reported; they count once that tip is reached (pending sends keep
                    // their change until then).
                    if u.height > t.tip {
                        continue;
                    }
                    let Some(k) = self.keys.get(&u.address) else {
                        continue;
                    };
                    // Only standard P2PKH outputs to our own key are ever used.
                    if u.script
                        != hex::encode(tx::p2pkh_script(&keys::hash160(&keys::pubkey_of(&k.sk))))
                    {
                        continue;
                    }
                    // Details missing (should not happen): the stricter case.
                    let coinbase = txs.get(&u.txid).is_none_or(|i| i.coinbase);
                    utxos.push(StoredUtxo { node: u, coinbase });
                }
                let new_state = TransparentState {
                    height: t.tip,
                    utxos,
                    txs,
                };
                if new_state.height != self.data.transparent.height
                    || new_state.txs != self.data.transparent.txs
                    || new_state.utxos.len() != self.data.transparent.utxos.len()
                    || new_state
                        .utxos
                        .iter()
                        .zip(&self.data.transparent.utxos)
                        .any(|(a, b)| a.node != b.node)
                {
                    changed = true;
                }
                self.data.transparent = new_state;
            }
            Some(Err(e)) => first_err = Some(e),
            None => {}
        }

        let mut scanned_done = false;
        if out.sapling_gen == self.sapling_gen {
            let before = self.data.sapling.as_ref().and_then(|s| s.tip.as_ref());
            let after = out.sapling.tip.as_ref();
            if before.map(|p| (p.height, &p.block_hash, &p.pq_coins))
                != after.map(|p| (p.height, &p.block_hash, &p.pq_coins))
                || self.data.sapling.as_ref().map(|s| s.txs.len()) != Some(out.sapling.txs.len())
            {
                changed = true;
            }
            self.data.sapling = Some(out.sapling);
            match out.scan {
                Some(Ok(r)) => scanned_done = r.done,
                Some(Err(e)) => {
                    first_err.get_or_insert(e);
                }
                None => {}
            }
        } else {
            more = true;
        }

        // Settle pending sends: drop those mined, or expired and not in the mempool.
        let scanned = self
            .data
            .sapling
            .as_ref()
            .and_then(|s| s.scanned_height())
            .unwrap_or(0);
        let t_height = self.data.transparent.height;
        // Mined only once its block is final in both the scan and the transparent state: its
        // effect is in the balance before the pending entry goes, and until then a reorg can
        // remove the block, after which zecnerod does not take the transaction back into its
        // mempool and the next round broadcasts it again. (A caching node can answer address
        // queries from a newer block than its tip.)
        let settled_at = scanned.min(t_height);
        let mined = |txid: &str, d: &WalletData| {
            let at = |t: &TxInfo| {
                t.height
                    .is_some_and(|h| h + crate::sapling::REORG_DEPTH <= settled_at)
            };
            d.transparent.txs.get(txid).is_some_and(at)
                || d.sapling
                    .as_ref()
                    .is_some_and(|s| s.txs.get(txid).is_some_and(at))
        };
        let before = self.data.pending.len();
        let pending = std::mem::take(&mut self.data.pending);
        let mut keep = vec![];
        for p in pending {
            let expired = tip >= p.expiry_height
                && scanned >= p.expiry_height
                && t_height >= p.expiry_height
                && out.mempool.as_ref().is_some_and(|m| !m.contains(&p.txid));
            if !mined(&p.txid, &self.data) && !expired {
                keep.push(p);
            }
        }
        self.data.pending = keep;
        if self.data.pending.len() != before || new_addresses > 0 {
            changed = true;
        }
        if changed {
            self.save()?;
        }
        if let Some(e) = first_err {
            return Err(e);
        }
        let s = self.sync_state();
        Ok(SyncReport {
            tip_height: tip,
            new_addresses,
            utxos: self.data.transparent.utxos.len() as u32,
            done: !more && scanned_done && s.caught_up,
            scanned_height: s.scanned_height,
        })
    }

    /// Syncs with the node until the wallet has caught up: gap-limit address discovery,
    /// transparent coins and transactions, and the Sapling scan. Saves after every round
    /// (about every 10 seconds of scanning).
    pub fn sync(&mut self) -> Result<SyncReport> {
        let mut new_addresses = 0;
        let mut last = None;
        let mut stalls = 0;
        loop {
            let job = self.begin_sync()?;
            let out = job.run(Some(Duration::from_secs(10)));
            let r = self.finish_sync(out)?;
            new_addresses += r.new_addresses;
            if r.done {
                return Ok(SyncReport { new_addresses, ..r });
            }
            let pos = (r.scanned_height, r.tip_height, self.order.len(), r.utxos);
            if last == Some(pos) {
                stalls += 1;
                if stalls >= 3 {
                    return Err(WalletError::Internal(format!(
                        "sync made no progress (scanned {:?}, node {}); try again",
                        r.scanned_height, r.tip_height
                    )));
                }
            } else {
                stalls = 0;
            }
            last = Some(pos);
        }
    }

    fn locked_nullifiers(&self) -> HashSet<String> {
        self.data
            .pending
            .iter()
            .flat_map(|p| p.nullifiers.iter().cloned())
            .collect()
    }

    fn spendable_orchard_notes(&self) -> Vec<crate::orchard_pool::OrchardNoteRec> {
        let locked = self.locked_nullifiers();
        let Some(st) = &self.data.sapling else {
            return vec![];
        };
        let Some(h) = st.scanned_height() else {
            return vec![];
        };
        st.orchard_notes()
            .iter()
            .filter(|n| n.spent_in.is_none() && !locked.contains(&n.nullifier) && n.height <= h)
            .cloned()
            .collect()
    }

    fn spendable_ironwood_notes(&self) -> Vec<crate::orchard_pool::OrchardNoteRec> {
        let locked = self.locked_nullifiers();
        let Some(st) = &self.data.sapling else {
            return vec![];
        };
        let Some(h) = st.scanned_height() else {
            return vec![];
        };
        st.ironwood_notes()
            .iter()
            .filter(|n| n.spent_in.is_none() && !locked.contains(&n.nullifier) && n.height <= h)
            .cloned()
            .collect()
    }

    /// Sapling notes a payment built now may spend: none where the network has no Sapling.
    fn sapling_notes_now(&self) -> Vec<crate::sapling::NoteRec> {
        if self.sapling_allowed() {
            self.spendable_notes()
        } else {
            vec![]
        }
    }

    fn spendable_notes(&self) -> Vec<crate::sapling::NoteRec> {
        let locked = self.locked_nullifiers();
        let Some(st) = &self.data.sapling else {
            return vec![];
        };
        let Some(h) = st.scanned_height() else {
            return vec![];
        };
        st.notes()
            .iter()
            .filter(|n| n.spent_in.is_none() && !locked.contains(&n.nullifier) && n.height <= h)
            .cloned()
            .collect()
    }

    /// The wallet's Sapling receive address (diversifier index 0 or the latest one handed
    /// out by `new_sapling_address`). v2.1. Refused with `OrchardOnly` on a network without
    /// Sapling (Mainnet): use `unified_address` (API v4.3).
    pub fn sapling_address(&self) -> Result<AddressInfo> {
        if !self.sapling_allowed() {
            return Err(self.no_sapling_address());
        }
        let st = self
            .data
            .sapling
            .as_ref()
            .ok_or_else(|| WalletError::Internal("no sapling state".into()))?;
        let (j, a) = self
            .view
            .sapling_address_from(st.current_diversifier.unwrap_or(0))?;
        Ok(self.sapling_info(j, &a))
    }

    /// A fresh diversified Sapling address (all are scanned by the same key). v2.1. Refused
    /// with `OrchardOnly` on a network without Sapling: use `new_unified_address` (API v4.3).
    pub fn new_sapling_address(&mut self) -> Result<AddressInfo> {
        if !self.sapling_allowed() {
            return Err(self.no_sapling_address());
        }
        let j = self.next_address_index()?;
        let (j, a) = self.view.sapling_address_from(j)?;
        Ok(self.sapling_info(j, &a))
    }

    fn no_sapling_address(&self) -> WalletError {
        WalletError::OrchardOnly(format!(
            "{} {} is Orchard only{} and has no Sapling addresses: give payers the unified address ({}) instead",
            self.coin_name(),
            self.data.network,
            self.orchard_only_since(),
            self.unified_hint()
        ))
    }

    /// Whether this wallet's unified addresses carry a Sapling receiver: where the network
    /// allows Sapling and the wallet has a Sapling key.
    fn unified_has_sapling(&self) -> bool {
        self.sapling_allowed() && self.view.sapling.is_some()
    }

    /// The first address index at or after `j` that can be handed out. With a Sapling
    /// receiver it must be a valid Sapling diversifier index; without one (Orchard only)
    /// every index is valid, so a watch-only copy that holds only the Orchard key counts the
    /// same indices.
    fn address_index_from(&self, j: u128) -> Result<u128> {
        if self.unified_has_sapling() {
            Ok(self.view.sapling_address_from(j)?.0)
        } else {
            Ok(j)
        }
    }

    /// Moves to the next address index, strictly after the current one (the default one
    /// counts as current), saves it, and returns it.
    pub(crate) fn next_address_index(&mut self) -> Result<u128> {
        let st = self
            .data
            .sapling
            .as_ref()
            .ok_or_else(|| WalletError::Internal("no sapling state".into()))?;
        let current = match st.current_diversifier {
            Some(j) => j,
            None => self.address_index_from(0)?,
        };
        let j = self.address_index_from(current.max(st.next_diversifier.saturating_sub(1)) + 1)?;
        // Set for any wallet that reaches here: `sapling_allowed` above implies the state exists.
        let st = self.data.sapling.as_mut().expect("checked above");
        st.next_diversifier = j + 1;
        st.current_diversifier = Some(j);
        self.save()?;
        Ok(j)
    }

    fn sapling_info(&self, j: u128, a: &sapling::PaymentAddress) -> AddressInfo {
        AddressInfo {
            address: crate::sapling::encode_address(self.data.coin, self.data.network, a),
            kind: AddressKind::Sapling,
            index: u32::try_from(j).ok(),
            path: Some(format!(
                "m_Sapling/32'/{}'/0' d{}",
                { zcash_protocol::consensus::NetworkConstants::coin_type(&crate::params::ZcashParams::new(self.data.coin, self.data.network)) },
                j
            )),
            label: None,
        }
    }

    /// The wallet's unified address (ZIP-316) at the current address index (the one
    /// `sapling_address` shows): its Orchard receiver, and its Sapling receiver where the
    /// network has Sapling. Mainnet's carries the Orchard receiver only. No transparent
    /// receiver (API v4.3): the transparent address is for mined coins, see `receive_address`.
    /// Never saves, never touches the node. API v4.
    pub fn unified_address(&self) -> Result<AddressInfo> {
        let st = self
            .data
            .sapling
            .as_ref()
            .ok_or_else(|| WalletError::Internal("no sapling state".into()))?;
        self.shielded_unified_address(st.current_diversifier.unwrap_or(0))
    }

    /// The unified address at the first address index >= `j` that can be handed out (API
    /// v4.2): an Orchard receiver, a Sapling one where the network has Sapling, never a
    /// transparent one. What an exchange gives as a deposit address.
    pub fn shielded_unified_address(&self, j: u128) -> Result<AddressInfo> {
        let j = self.address_index_from(j)?;
        let oa = self.view.orchard_address(j).ok_or_else(|| {
            WalletError::WatchOnly("this watch-only wallet has no Orchard key, so no unified address; use a Sapling address".into())
        })?;
        let c = zcash_protocol::consensus::NetworkConstants::coin_type(&crate::params::ZcashParams::new(self.data.coin, self.data.network));
        let (sa, path) = if self.unified_has_sapling() {
            let (_, sa) = self.view.sapling_address_from(j)?;
            (
                Some(sa),
                format!("m_Orchard/32'/{c}'/0' + m_Sapling/32'/{c}'/0' d{j}"),
            )
        } else {
            (None, format!("m_Orchard/32'/{c}'/0' d{j}"))
        };
        Ok(AddressInfo {
            address: crate::orchard_pool::encode_unified(
                self.data.coin,
                self.data.network,
                &oa,
                sa.as_ref(),
                None,
            )?,
            kind: AddressKind::Unified,
            index: u32::try_from(j).ok(),
            path: Some(path),
            label: None,
        })
    }

    /// Whether a seeded ZEC wallet can issue a PQ address from its scan state.
    pub fn pq_receive_available(&self) -> bool {
        let coin = self.data.coin;
        let network = self.data.network;
        let Some(point) = self.data.sapling.as_ref().and_then(|s| s.tip.as_ref()) else {
            return false;
        };
        !self.is_watch_only()
            && self.view.pq_receivers.is_some()
            && point.pq_coins.is_some()
            && crate::params::pq_active(coin, network, point.height)
            && crate::params::pq_active(coin, network, self.chain_tip())
    }

    /// Issue the stable ZIP 333 index-0 address. The caller must obtain consent
    /// to publicly linked payments before setting `accept_reuse`.
    pub fn pq_receive_address(&mut self, accept_reuse: bool) -> Result<Option<String>> {
        if !self.pq_receive_available() || (!accept_reuse && !self.data.pq_issued_with_consent) {
            return Ok(None);
        }
        let Some(pq) = &self.view.pq_receivers else {
            return Ok(None);
        };
        // Orchard index 0 may already have appeared in a shielded address. A
        // PQ-only UA both avoids linking it and ensures the test pays the PQ pool.
        let address = crate::orchard_pool::encode_pq_unified(self.data.coin, self.data.network, None, None, pq, 0)?;
        if !self.data.pq_issued_with_consent {
            self.data.pq_issued_with_consent = true;
            if let Err(e) = self.save() {
                self.data.pq_issued_with_consent = false;
                return Err(e);
            }
        }
        Ok(Some(address))
    }

    /// A unified address with fresh shielded receivers: moves to the next address index and
    /// returns the unified address there. API v4.
    pub fn new_unified_address(&mut self) -> Result<AddressInfo> {
        self.next_address_index()?;
        self.unified_address()
    }

    /// A handle for polling scan progress from another thread (`scanned` / `target`
    /// heights) while `sync`, `rescan` or `balance` runs. Take it before locking the wallet
    /// for the long call. v2.2.
    pub fn scan_progress(&self) -> std::sync::Arc<crate::sapling::ScanProgress> {
        self.progress.clone()
    }

    /// Forget shielded scan state and rescan from `birthday` (default: the current
    /// birthday). Transparent state always comes fresh from the node. v2.1.
    pub fn rescan(&mut self, birthday: Option<u32>) -> Result<SyncReport> {
        let st = self
            .data
            .sapling
            .as_mut()
            .ok_or_else(|| WalletError::Internal("no sapling state".into()))?;
        let b = birthday.unwrap_or(st.birthday).max(1);
        let next = st.next_diversifier;
        let cur = st.current_diversifier;
        *st = crate::sapling::SaplingState::new(b);
        st.next_diversifier = next;
        st.current_diversifier = cur;
        self.sapling_gen += 1;
        self.save()?;
        self.sync()
    }

    /// As `rescan`, without syncing: the next sync round starts the scan over. API v3.
    pub fn reset_scan(&mut self, birthday: Option<u32>) -> Result<u32> {
        let st = self
            .data
            .sapling
            .as_mut()
            .ok_or_else(|| WalletError::Internal("no sapling state".into()))?;
        let b = birthday.unwrap_or(st.birthday).max(1);
        let (next, cur) = (st.next_diversifier, st.current_diversifier);
        *st = crate::sapling::SaplingState::new(b);
        st.next_diversifier = next;
        st.current_diversifier = cur;
        self.sapling_gen += 1;
        self.progress
            .scanned
            .store(b.saturating_sub(1), std::sync::atomic::Ordering::Relaxed);
        self.save()?;
        Ok(b)
    }

    fn locked(&self) -> HashSet<String> {
        self.data
            .pending
            .iter()
            .flat_map(|p| p.inputs.iter().cloned())
            .collect()
    }

    /// True when mature coinbase counts as `spendable` (the session opt-in is on), false
    /// when it is `coinbase_shield_only` (the default, Mainnet rule).
    pub fn transparent_coinbase_spendable(&self) -> bool {
        self.coinbase_spendable()
    }

    fn coinbase_spendable(&self) -> bool {
        self.allow_unshielded_coinbase
    }

    /// The node's tip as of the last sync round (the transparent refresh height before the
    /// first round of this session).
    pub(crate) fn chain_tip(&self) -> u32 {
        self.node
            .as_ref()
            .map(|n| n.tip)
            .unwrap_or(self.data.transparent.height)
    }

    fn spendable_coins(&self) -> Vec<Coin> {
        let locked = self.locked();
        let target = self.data.transparent.height + 1;
        self.data
            .transparent
            .utxos
            .iter()
            .filter(|u| !locked.contains(&format!("{}:{}", u.node.txid, u.node.output_index)))
            .filter(|u| {
                !u.coinbase
                    || (self.coinbase_spendable()
                        && target.saturating_sub(u.node.height) >= self.policy().coinbase_maturity())
            })
            .map(|u| Coin {
                txid: u.node.txid.clone(),
                vout: u.node.output_index,
                value: u.node.satoshis,
                address: u.node.address.clone(),
                height: u.node.height,
            })
            .collect()
    }

    pub fn balance(&mut self) -> Result<Balance> {
        self.sync_if_auto()?;
        Ok(self.local_balance())
    }

    /// The balance from the last sync, without touching the node. `tip_height` is the
    /// transparent refresh height; shielded amounts are as of the scanned height (see
    /// `sync_state`). API v3.
    pub fn local_balance(&self) -> Balance {
        let locked = self.locked();
        let target = self.data.transparent.height + 1;
        let mut b = Balance {
            tip_height: self.data.transparent.height,
            ..Default::default()
        };
        for u in &self.data.transparent.utxos {
            if locked.contains(&format!("{}:{}", u.node.txid, u.node.output_index)) {
                continue;
            }
            let v = u.node.satoshis;
            if !u.coinbase {
                b.spendable += v;
            } else if target.saturating_sub(u.node.height) < self.policy().coinbase_maturity() {
                b.immature += v;
            } else if self.coinbase_spendable() {
                b.spendable += v;
            } else {
                b.coinbase_shield_only += v;
            }
        }
        // A send stays pending until both the transparent state and the scan include its block
        // (`finish_sync`); in the one that does, its change is already a coin or a note.
        let in_block = |txs: Option<&BTreeMap<String, TxInfo>>, at: u32, txid: &str| {
            txs.and_then(|t| t.get(txid))
                .and_then(|t| t.height)
                .is_some_and(|h| h <= at)
        };
        let t = &self.data.transparent;
        let z = self.data.sapling.as_ref();
        let scanned = z.and_then(|s| s.scanned_height()).unwrap_or(0);
        let t_pending = |p: &&PendingTx| !in_block(Some(&t.txs), t.height, &p.txid);
        let z_pending = |p: &&PendingTx| !in_block(z.map(|s| &s.txs), scanned, &p.txid);
        b.pending_incoming = self
            .data
            .pending
            .iter()
            .filter(t_pending)
            .map(|p| p.change)
            .sum();
        let sapling: Zatoshis = self.spendable_notes().iter().map(|n| n.value).sum();
        if self.sapling_allowed() {
            b.shielded_spendable = sapling;
        } else {
            b.sapling_frozen = sapling;
        }
        b.shielded_pending = self
            .data
            .pending
            .iter()
            .filter(z_pending)
            .map(|p| p.shielded_change)
            .sum();
        b.orchard_spendable = self.spendable_orchard_notes().iter().map(|n| n.value).sum();
        b.orchard_pending = self
            .data
            .pending
            .iter()
            .filter(z_pending)
            .map(|p| p.orchard_change)
            .sum();
        b.ironwood_spendable = self.spendable_ironwood_notes().iter().map(|n| n.value).sum();
        // Ironwood change of our own unconfirmed sends (ZIP 258): separate from the
        // Sapling/Orchard change fields, since from Nu6.3 new shielded value goes there.
        b.ironwood_pending = self
            .data
            .pending
            .iter()
            .filter(z_pending)
            .map(|p| p.ironwood_change)
            .sum();
        b.pq_received = z
            .and_then(|s| s.tip.as_ref())
            .and_then(|p| p.pq_coins.as_ref())
            .map(|coins| coins.iter().fold(0u64, |sum, c| sum.saturating_add(c.value)))
            .unwrap_or(0);
        b.total = b.spendable
            + b.immature
            + b.coinbase_shield_only
            + b.pending_incoming
            + b.shielded_spendable
            + b.shielded_pending
            + b.orchard_spendable
            + b.orchard_pending
            + b.ironwood_spendable
            + b.ironwood_pending;
        b
    }

    pub fn history(&mut self, limit: usize) -> Result<Vec<HistoryEntry>> {
        self.sync_if_auto()?;
        Ok(self.local_history(limit))
    }

    /// History from what the wallet has on file, newest first, without touching the node.
    /// Shielded transactions come from the wallet's own scan, so the node is never asked
    /// about them. API v3.
    pub fn local_history(&self, limit: usize) -> Vec<HistoryEntry> {
        let ours: HashSet<&String> = self.order.iter().collect();
        let t_txs = &self.data.transparent.txs;
        let empty = BTreeMap::new();
        let z_txs = self.data.sapling.as_ref().map(|s| &s.txs).unwrap_or(&empty);
        let notes: &[crate::sapling::NoteRec] =
            self.data.sapling.as_ref().map(|s| s.notes()).unwrap_or(&[]);
        let onotes: &[crate::orchard_pool::OrchardNoteRec] = self
            .data
            .sapling
            .as_ref()
            .map(|s| s.orchard_notes())
            .unwrap_or(&[]);
        // Ironwood is a second Orchard-protocol pool (own tree, own notes). On a ZEC wallet
        // past NU6.3 it is where new value lives, so the history must read its notes too or
        // every tx nets to 0 and shows no direction.
        let inotes: &[crate::orchard_pool::OrchardNoteRec] =
            self.data.sapling.as_ref().map(|s| s.ironwood_notes()).unwrap_or(&[]);
        let tip = self.chain_tip().max(
            self.data
                .sapling
                .as_ref()
                .and_then(|s| s.scanned_height())
                .unwrap_or(0),
        );

        let mut out = vec![];
        let mut seen = HashSet::new();
        for info in t_txs.values().chain(z_txs.values()) {
            if !seen.insert(info.txid.clone()) {
                continue;
            }
            let pq = z_txs.get(&info.txid).and_then(|t| t.pq.as_ref());
            out.push(self.entry(info, &ours, t_txs, notes, onotes, inotes, tip, pq));
        }
        // Our own sends not seen in a block yet.
        let own_z = self
            .view
            .sapling_change_address()
            .map(|a| crate::sapling::encode_address(self.data.coin, self.data.network, &a))
            .unwrap_or_default();
        let own_o = self
            .view
            .orchard_change_address()
            .and_then(|a| {
                crate::orchard_pool::encode_orchard_only(self.data.coin, self.data.network, &a).ok()
            })
            .unwrap_or_default();
        for p in &self.data.pending {
            if seen.contains(&p.txid) {
                continue;
            }
            let to_self = ours.contains(&p.to)
                || (!own_z.is_empty() && p.to == own_z)
                || (!own_o.is_empty() && p.to == own_o);
            let spent = if to_self { p.fee } else { p.amount + p.fee };
            out.push(HistoryEntry {
                txid: p.txid.clone(),
                height: None,
                confirmations: 0,
                time: Some(p.created as i64),
                net: -(spent as i64),
                fee: Some(p.fee),
                is_coinbase: false,
                counterparties: if to_self || p.to.is_empty() {
                    vec![]
                } else {
                    vec![p.to.clone()]
                },
                shielded: !p.nullifiers.is_empty()
                    || p.shielded_change > 0
                    || p.orchard_change > 0
                    || p.ironwood_change > 0,
                memos: vec![],
                orchard: p.orchard_change > 0 || p.ironwood_change > 0,
            });
        }
        out.sort_by(|a, b| {
            let ka = a.height.unwrap_or(u32::MAX);
            let kb = b.height.unwrap_or(u32::MAX);
            kb.cmp(&ka)
                .then(b.time.cmp(&a.time))
                .then(a.txid.cmp(&b.txid))
        });
        out.truncate(limit);
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn entry(
        &self,
        t: &TxInfo,
        ours: &HashSet<&String>,
        t_txs: &BTreeMap<String, TxInfo>,
        notes: &[crate::sapling::NoteRec],
        onotes: &[crate::orchard_pool::OrchardNoteRec],
        inotes: &[crate::orchard_pool::OrchardNoteRec],
        tip: u32,
        pq: Option<&crate::sapling::PqActivity>,
    ) -> HistoryEntry {
        let id = &t.txid;
        let pending = self.data.pending.iter().find(|p| &p.txid == id);
        let mut received = pq.map_or(0, |p| p.received as i64);
        let mut out_total = 0i64;
        let mut counterparties = vec![];
        for (v, a) in &t.outputs {
            out_total += *v as i64;
            match a {
                Some(a) if ours.contains(a) => received += *v as i64,
                Some(a) => counterparties.push(a.clone()),
                None => {}
            }
        }
        // An input is ours only if it spends an output of one of our transactions (every
        // transaction paying our addresses is on file).
        let pq_spent = pq.map_or(0, |p| p.spent) as i64;
        let pq_tx = pq.is_some() || t.pq.is_some();
        // Compact blocks omit the legacy legs. For our own PQ sends the persisted
        // preview supplies the change (and any self-payment) until RPC fills them in.
        if t.compact && pq_spent > 0 {
            if let Some(p) = pending {
                received += p.change as i64;
                if ours.contains(&p.to) {
                    received += p.amount as i64;
                }
            }
        }
        let mut spent = pq_spent;
        let mut in_total = 0i64;
        let mut all_ours = !t.coinbase;
        for (ptx, n) in &t.inputs {
            match t_txs.get(ptx).and_then(|p| p.outputs.get(*n as usize)) {
                Some((v, Some(a))) if ours.contains(a) => {
                    spent += *v as i64;
                    in_total += *v as i64;
                }
                _ => all_ours = false,
            }
        }
        let o_in: i64 = onotes
            .iter()
            .filter(|n| &n.txid == id)
            .map(|n| n.value as i64)
            .sum();
        let o_spent: i64 = onotes
            .iter()
            .filter(|n| n.spent_in.as_deref() == Some(id.as_str()))
            .map(|n| n.value as i64)
            .sum();
        let z_in: i64 = notes
            .iter()
            .filter(|n| &n.txid == id)
            .map(|n| n.value as i64)
            .sum::<i64>()
            + o_in
            + inotes
                .iter()
                .filter(|n| &n.txid == id)
                .map(|n| n.value as i64)
                .sum::<i64>();
        let z_spent: i64 = notes
            .iter()
            .filter(|n| n.spent_in.as_deref() == Some(id.as_str()))
            .map(|n| n.value as i64)
            .sum::<i64>()
            + o_spent
            + inotes
                .iter()
                .filter(|n| n.spent_in.as_deref() == Some(id.as_str()))
                .map(|n| n.value as i64)
                .sum::<i64>();
        let our_spends = notes
            .iter()
            .filter(|n| n.spent_in.as_deref() == Some(id.as_str()))
            .count() as u32;
        if t.sapling_spends != our_spends {
            all_ours = false;
        }
        // Orchard/Ironwood actions hide which spends are dummies: value leaving the pool
        // counts as ours only if we spent notes in this transaction. Both pools produce a
        // non-zero value balance (Orchard spendable, Ironwood receiving new value from
        // Nu6.3, ZIP 258), so check both.
        let i_our_spends = inotes
            .iter()
            .filter(|n| n.spent_in.as_deref() == Some(id.as_str()))
            .count();
        let our_orchard_family =
            onotes.iter().filter(|n| n.spent_in.as_deref() == Some(id.as_str())).count()
                + i_our_spends;
        if (t.orchard_value_balance > 0 || t.ironwood_value_balance > 0)
            && our_orchard_family == 0
        {
            all_ours = false;
        }
        let memos: Vec<String> = notes
            .iter()
            .filter(|n| &n.txid == id && !n.internal)
            .map(|n| &n.memo)
            .chain(
                onotes
                    .iter()
                    .filter(|n| &n.txid == id && !n.internal)
                    .map(|n| &n.memo),
            )
            .filter_map(|m| crate::sapling::memo_text(m))
            .filter(|m| !m.is_empty())
            .collect();
        let fee = if pq_tx {
            if spent > 0 || z_spent > 0 {
                t.pq.as_ref().and_then(|p| p.fee)
                    .or_else(|| pq.and_then(|p| p.fee))
                    .or_else(|| pending.filter(|_| pq_spent > 0).map(|p| p.fee))
            } else {
                None
            }
        } else if !t.compact && all_ours && (in_total > 0 || t.sapling_spends > 0 || our_orchard_family > 0) {
            let f = in_total - out_total
                + t.sapling_value_balance
                + t.orchard_value_balance
                + t.ironwood_value_balance;
            (f >= 0).then_some(f as u64)
        } else {
            None
        };
        if spent == 0 && z_spent == 0 {
            counterparties.clear();
        } else {
            for (a, _) in &t.sent_to {
                if !counterparties.contains(a) {
                    counterparties.push(a.clone());
                }
            }
        }
        if let Some(p) = pending {
            if spent + z_spent > 0
                && !p.to.is_empty()
                && !counterparties.contains(&p.to)
                && !ours.contains(&p.to)
            {
                counterparties.push(p.to.clone());
            }
        }
        HistoryEntry {
            txid: id.clone(),
            height: t.height,
            confirmations: t.height.map(|h| tip.saturating_sub(h) + 1).unwrap_or(0),
            time: t.time,
            net: received - spent + z_in - z_spent,
            fee,
            is_coinbase: t.coinbase,
            counterparties,
            shielded: z_in > 0 || z_spent > 0,
            memos,
            orchard: o_in > 0 || o_spent > 0,
        }
    }

    // ------------------------------------------------------------------ sending

    fn pq_spendable_coins(&self) -> &[crate::sapling::PqCoin] {
        self.data.sapling.as_ref()
            .and_then(|s| s.tip.as_ref())
            .and_then(|p| p.pq_coins.as_deref())
            .unwrap_or_default()
    }

    /// Explicit opt-in to spending confirmed ZIP 333 coins on Zcash testnet.
    /// Pays a legacy transparent address; any change goes to a fresh internal
    /// transparent address. PQ coins are never selected by ordinary sends.
    pub fn preview_send_pq(&mut self, to: &str, amount: Zatoshis) -> Result<SendPreview> {
        self.require_spend("PQ spending needs a wallet seed")?;
        if self.data.coin != crate::params::ZcashCoin::Zcash || self.data.network != Network::Testnet {
            return Err(WalletError::Refused("experimental PQ spending requires Zcash testnet".into()));
        }
        let dest = keys::parse_destination(self.data.coin, self.data.network, to)?;
        self.sync_if_auto()?;
        self.check_send_gate()?;
        let target = self.chain_tip() + 1;
        let expiry = self.expiry_for(target, true)?;
        tx::pq::check_branch(self.data.coin, self.data.network, target, expiry)?;
        if !self.pq_receive_available() {
            return Err(WalletError::Refused("sync through NU8 before spending PQ coins".into()));
        }
        if self.data.sapling.as_ref().and_then(|s| s.scanned_height()) != Some(self.chain_tip()) {
            return Err(WalletError::NotSynced("PQ checkpoint is not at the node tip; sync again".into()));
        }
        let seed = self.seed()?;
        let (_, public_key) = crate::viewkey::ViewingKeys::seed_pq_signer(self.data.network, &seed[..])?;
        let change_index = self.data.next_internal;
        let sk = keys::derive_secret(self.data.coin, self.data.network, &seed[..], Chain::Internal, change_index)?;
        let change_address = keys::address_of(self.data.coin, self.data.network, &sk);
        let change_dest = keys::Destination::P2pkh(keys::hash160(&keys::pubkey_of(&sk)));
        let locked = self.locked();
        let coins = self.pq_spendable_coins().iter()
            .filter(|c| !locked.contains(&tx::pq::lock_key(c)))
            .cloned().collect();
        let plan = tx::pq::select(coins, &public_key, &dest.to_transparent(), &change_dest.to_transparent(),
            amount, target, expiry, self.input_cap)?;
        let mut id = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut id);
        let preview = SendPreview {
            id: hex::encode(id),
            to: to.trim().to_string(),
            amount: plan.amount,
            fee: plan.fee,
            change: plan.change,
            change_address: (plan.change > 0).then_some(change_address),
            inputs: plan.inputs.len() as u32,
            total_in: tx::sum_zat(plan.inputs.iter().map(|c| c.value))?,
            dust_added_to_fee: 0,
            is_sweep: false,
            expiry_height: expiry,
            kind: "pq".into(),
            memo: None,
            notes: 0,
            orchard_notes: 0,
            own_pool: String::new(),
            recipients: vec![],
        };
        self.previews.insert(preview.id.clone(), PreviewState {
            preview: preview.clone(),
            kind: PlanKind::Pq { plan, dest, change_index },
            created: now(),
            target_height: target,
        });
        Ok(preview)
    }

    /// Send from transparent funds. `to` may be a transparent or a Sapling address; a
    /// Sapling recipient makes this a t->z transaction whose change is shielded.
    pub fn preview_send(&mut self, to: &str, amount: Zatoshis) -> Result<SendPreview> {
        self.preview_send_memo(to, amount, None)
    }

    /// As `preview_send`, with a memo for a Sapling recipient (v2.1). A memo with a
    /// transparent recipient is refused.
    pub fn preview_send_memo(
        &mut self,
        to: &str,
        amount: Zatoshis,
        memo: Option<&str>,
    ) -> Result<SendPreview> {
        self.require_spend("sending needs a spending key")?;
        let recipient = self.parse_recipient(to, memo)?;
        self.sync_if_auto()?;
        self.check_send_gate()?;
        let recipient = self.gate_orchard_recipient(recipient)?;
        let coins = self.spendable_coins();
        match recipient {
            crate::shield::Recipient::Transparent(a) => {
                let dest = keys::parse_destination(self.data.coin, self.data.network, &a)?;
                let plan = tx::select_at_most(&coins, amount, self.input_cap)?;
                self.make_preview(to, dest, plan, false)
            }
            r => {
                let plan = self.select_shielded(&coins, &[], &[], &[], Some(r), amount)?;
                self.make_shielded_preview(to, plan, "transparent", false)
            }
        }
    }

    /// Sweep only the coins of one wallet address (e.g. a just-imported key) to `to`.
    /// Mature coinbase is included only with the unshielded-coinbase opt-in; otherwise use
    /// `preview_shield_from`. v2.2.
    pub fn preview_sweep_from(&mut self, from: &str, to: &str) -> Result<SendPreview> {
        self.require_spend("sweeping needs a spending key")?;
        if !self.keys.contains_key(from.trim()) {
            return Err(WalletError::InvalidAddress(format!(
                "{from} is not an address of this wallet"
            )));
        }
        if self.is_shielded_destination(to) {
            return self.sweep_shielded(Some(from.trim().to_string()), to);
        }
        let dest = keys::parse_destination(self.data.coin, self.data.network, to)?;
        if self.shielded_only() {
            return Err(self.refuse_transparent_recipient(to.trim()));
        }
        self.sync_if_auto()?;
        self.check_send_gate()?;
        let coins: Vec<Coin> = self
            .spendable_coins()
            .into_iter()
            .filter(|c| c.address == from.trim())
            .collect();
        let plan = tx::select_sweep_at_most(&coins, self.input_cap)?;
        self.make_preview(to, dest, plan, true)
    }

    /// As `preview_shield`, limited to the coins of one wallet address. v2.2.
    pub fn preview_shield_from(&mut self, from: &str) -> Result<SendPreview> {
        if !self.keys.contains_key(from.trim()) {
            return Err(WalletError::InvalidAddress(format!(
                "{from} is not an address of this wallet"
            )));
        }
        self.shield_impl(
            Some(from.trim().to_string()),
            crate::shield::Pool::Orchard,
            tx::MAX_INPUTS,
        )
    }

    pub fn preview_sweep(&mut self, to: &str) -> Result<SendPreview> {
        self.require_spend("sweeping needs a spending key")?;
        if self.is_shielded_destination(to) {
            return self.sweep_shielded(None, to);
        }
        let dest = keys::parse_destination(self.data.coin, self.data.network, to)?;
        if self.shielded_only() {
            return Err(self.refuse_transparent_recipient(to.trim()));
        }
        self.sync_if_auto()?;
        self.check_send_gate()?;
        let coins = self.spendable_coins();
        let plan = tx::select_sweep_at_most(&coins, self.input_cap)?;
        self.make_preview(to, dest, plan, true)
    }

    /// A Sapling address, or a unified address with a Sapling or Orchard receiver.
    fn is_shielded_destination(&self, to: &str) -> bool {
        crate::sapling::decode_address(self.data.coin, self.data.network, to.trim()).is_some()
            || crate::orchard_pool::decode_unified(self.data.coin, self.data.network, to.trim())
                .ok()
                .flatten()
                .is_some_and(|r| r.orchard.is_some() || r.sapling.is_some())
    }

    /// Sweep to a Sapling address (API v3.2): every spendable transparent coin (of `from`
    /// only, if given) into one Sapling output, no change. Mature coinbase is included only
    /// with the unshielded-coinbase opt-in, as for a transparent sweep; `preview_shield` moves
    /// mined coins to the wallet's own Sapling address.
    fn sweep_shielded(&mut self, from: Option<String>, to: &str) -> Result<SendPreview> {
        let recipient = self.parse_recipient(to, None)?;
        self.sync_if_auto()?;
        self.check_send_gate()?;
        let recipient = self.gate_orchard_recipient(recipient)?;
        let mut coins: Vec<Coin> = self
            .spendable_coins()
            .into_iter()
            .filter(|c| from.as_ref().is_none_or(|f| &c.address == f))
            .collect();
        coins.sort_by(|a, b| {
            b.value
                .cmp(&a.value)
                .then(a.outpoint_key().cmp(&b.outpoint_key()))
        });
        coins.truncate(self.input_cap);
        if coins.is_empty() {
            return Err(WalletError::InsufficientFunds {
                needed: 1,
                spendable: 0,
            });
        }
        let total = tx::sum_zat(coins.iter().map(|c| c.value))?;
        let target = self.chain_tip() + 1;
        let orchard_to = matches!(recipient, crate::shield::Recipient::Orchard { .. });
        let shape = crate::shield::Shape {
            t_inputs: coins.len(),
            sapling_outputs: usize::from(!orchard_to),
            orchard_outputs: usize::from(orchard_to),
            ..Default::default()
        };
        let fee = crate::shield::zip317_fee(self.data.coin, self.data.network, target, &shape)?;
        if total < fee + tx::DUST {
            return Err(WalletError::InsufficientFunds {
                needed: fee + tx::DUST,
                spendable: total,
            });
        }
        if fee > tx::FEE_CAP {
            return Err(WalletError::FeeCapExceeded {
                fee,
                cap: tx::FEE_CAP,
            });
        }
        let plan = crate::shield::ShieldedPlan {
            t_inputs: coins,
            notes: vec![],
            orchard_notes: vec![],
            ironwood_notes: vec![],
            recipient: Some(recipient),
            amount: total - fee,
            more: vec![],
            change: 0,
            fee,
            own_pool: if orchard_to {
                crate::shield::Pool::Orchard
            } else {
                crate::shield::Pool::Sapling
            },
        };
        self.make_shielded_preview(to, plan, "transparent", true)
    }

    /// Spend shielded notes (Sapling and Orchard) to a transparent, Sapling or unified
    /// address, with an optional memo for a shielded recipient. Notes of the recipient's pool
    /// are used first. Change goes to the wallet's Orchard change address when Orchard notes
    /// are spent (or only Orchard is paid), else to its Sapling change address. v2.1; Orchard
    /// since v4.
    pub fn preview_send_shielded(
        &mut self,
        to: &str,
        amount: Zatoshis,
        memo: Option<&str>,
    ) -> Result<SendPreview> {
        self.require_spend("sending needs a spending key")?;
        let recipient = self.parse_recipient(to, memo)?;
        self.sync_if_auto()?;
        self.check_send_gate()?;
        let recipient = self.gate_orchard_recipient(recipient)?;
        let notes = self.sapling_notes_now();
        let onotes = self.orchard_notes_now();
        let inotes = self.ironwood_notes_now();
        let plan = self.select_shielded(&[], &notes, &onotes, &inotes, Some(recipient), amount)?;
        self.make_shielded_preview(to, plan, "shielded", false)
    }

    /// The largest amount that can be sent to `to` right now: the spendable
    /// balance minus the fee of a transaction that spends it all. Used by the
    /// Send-Max button so the amount shown is the amount that arrives.
    ///
    /// The selector is the authority on which inputs are spent and what the
    /// fee is, so the max is found by letting it select: request an amount,
    /// read the fee of the resulting plan, and subtract it — repeating until
    /// the requested amount and the resulting plan settle on the same figure
    /// (a sweep plan has no change, so `amount + fee == total_in`).
    pub fn preview_send_max_shielded(&mut self, to: &str, memo: Option<&str>) -> Result<SendPreview> {
        self.require_spend("sending needs a spending key")?;
        let recipient = self.parse_recipient(to, memo)?;
        self.sync_if_auto()?;
        self.check_send_gate()?;
        let recipient = self.gate_orchard_recipient(recipient)?;
        let notes = self.sapling_notes_now();
        let onotes = self.orchard_notes_now();
        let inotes = self.ironwood_notes_now();
        let total = tx::sum_zat(
            notes
                .iter()
                .map(|n| n.value)
                .chain(onotes.iter().map(|n| n.value))
                .chain(inotes.iter().map(|n| n.value)),
        )?;
        if total == 0 {
            return Err(WalletError::InsufficientFunds {
                needed: 1,
                spendable: 0,
            });
        }
        // Fixed point: amount = total_in - fee for the plan that spends
        // everything. `select_shielded` is the authority on which inputs are
        // picked and the fee. Starting at the whole balance can't pay the fee,
        // so a shortfall error steps the amount down by that shortfall and the
        // loop converges from there (item: send max).
        let mut amount = total;
        let mut plan: Option<crate::shield::ShieldedPlan> = None;
        for _ in 0..8 {
            if amount < tx::DUST {
                break;
            }
            let p = match self.select_shielded(
                &[],
                &notes,
                &onotes,
                &inotes,
                Some(recipient.clone()),
                amount,
            ) {
                Ok(p) => p,
                Err(WalletError::InsufficientFunds { needed, spendable })
                    if needed > spendable =>
                {
                    // A plan from an earlier step is for a larger amount: drop it.
                    plan = None;
                    amount = amount.saturating_sub(needed - spendable);
                    continue;
                }
                Err(e) => return Err(e),
            };
            let total_in = tx::sum_zat(
                p.t_inputs
                    .iter()
                    .map(|c| c.value)
                    .chain(p.notes.iter().map(|n| n.value))
                    .chain(p.orchard_notes.iter().map(|n| n.value))
                    .chain(p.ironwood_notes.iter().map(|n| n.value)),
            )?;
            // Max sendable with this shape: everything in, minus fee, no change.
            let max = total_in.saturating_sub(p.fee);
            let converged = max == amount;
            plan = Some(p);
            if converged {
                break;
            }
            amount = max;
        }
        let p = match plan {
            Some(p) => p,
            None => {
                return Err(WalletError::InsufficientFunds {
                    needed: tx::DUST,
                    spendable: total,
                })
            }
        };
        self.make_shielded_preview(to, p, "shielded", true)
    }

    /// Spend Sapling notes to several transparent or Sapling addresses in one transaction,
    /// for example a pool's batch payout. Recipients must be distinct. Change goes to the
    /// wallet's Sapling change address. v2.4.
    pub fn preview_send_many_shielded(&mut self, payments: &[Payment]) -> Result<SendPreview> {
        self.require_spend("sending needs a spending key")?;
        if payments.is_empty() {
            return Err(WalletError::InvalidAmount("no payments".into()));
        }
        if payments.len() > MAX_RECIPIENTS {
            return Err(WalletError::InvalidAmount(format!(
                "more than {MAX_RECIPIENTS} recipients"
            )));
        }
        let mut seen = HashSet::new();
        let mut planned = Vec::with_capacity(payments.len());
        for p in payments {
            if !seen.insert(p.to.trim().to_string()) {
                return Err(WalletError::InvalidAddress(format!(
                    "{} appears twice",
                    p.to.trim()
                )));
            }
            let recipient = self.parse_recipient(&p.to, p.memo.as_deref())?;
            planned.push(crate::shield::PlannedPayment {
                recipient,
                amount: p.amount,
            });
        }
        self.sync_if_auto()?;
        self.check_send_gate()?;
        let planned = planned
            .into_iter()
            .map(|p| {
                Ok(crate::shield::PlannedPayment {
                    recipient: self.gate_orchard_recipient(p.recipient)?,
                    amount: p.amount,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let notes = self.sapling_notes_now();
        let onotes = self.orchard_notes_now();
        let inotes = self.ironwood_notes_now();
        let plan = self.select_shielded_payments(&[], &notes, &onotes, &inotes, planned)?;
        let mut preview = self.make_shielded_preview(&payments[0].to, plan, "shielded", false)?;
        let recipients: Vec<Payment> = payments
            .iter()
            .map(|p| Payment {
                to: p.to.trim().to_string(),
                amount: p.amount,
                memo: p.memo.clone().filter(|m| !m.is_empty()),
            })
            .collect();
        if let Some(st) = self.previews.get_mut(&preview.id) {
            st.preview.recipients = recipients.clone();
        }
        preview.recipients = recipients;
        Ok(preview)
    }

    /// Shield mature coinbase (and any other spendable transparent coins) into the
    /// wallet's own Orchard address (Sapling before NU1). This is how mined coins become
    /// spendable under the Mainnet rule. v2.1; Orchard by default since API v4.3. Immature
    /// coinbase stays where it is: see `immature_coinbase`.
    pub fn preview_shield(&mut self) -> Result<SendPreview> {
        self.shield_impl(None, crate::shield::Pool::Orchard, tx::MAX_INPUTS)
    }

    /// As `preview_shield`, into the wallet's own address in `pool` (Orchard: the internal
    /// Orchard address of this wallet's account). API v4. `Pool::Sapling` is refused with
    /// `OrchardOnly` where the network has no Sapling.
    pub fn preview_shield_to(&mut self, pool: crate::shield::Pool) -> Result<SendPreview> {
        self.shield_impl(None, pool, tx::MAX_INPUTS)
    }

    /// Moves the wallet's spendable balance outside the Ironwood pool into Ironwood:
    /// every mature transparent coin and every spendable Sapling and Orchard note,
    /// into one Ironwood output at the wallet's own address, less the ZIP-317 fee.
    /// After Nu6.3 the Orchard pool is spend-only and new shielded value lives in
    /// Ironwood (ZIP 258), so this is the "move my shielded balance into Ironwood"
    /// action. None of the inputs are Ironwood notes: those are already there.
    /// Spends the largest inputs that fit in one transaction (`input_cap` and
    /// `MAX_TX_BYTES`); `InsufficientFunds` when there is nothing outside Ironwood.
    /// Confirm with `confirm_send`, or `sign_send` + `broadcast`.
    pub fn preview_shield_to_ironwood(&mut self) -> Result<SendPreview> {
        self.require_spend("shielding needs a spending key")?;
        self.sync_if_auto()?;
        self.check_send_gate()?;
        if !self.ironwood_active() {
            return Err(WalletError::Refused(
                "Ironwood is not active yet: it starts at Nu6.3".into(),
            ));
        }
        let target = self.chain_tip() + 1;
        let locked = self.locked();
        let mut coins: Vec<Coin> = self
            .data
            .transparent
            .utxos
            .iter()
            .filter(|u| !locked.contains(&format!("{}:{}", u.node.txid, u.node.output_index)))
            .filter(|u| {
                !u.coinbase
                    || target.saturating_sub(u.node.height) >= self.policy().coinbase_maturity()
            })
            .map(|u| Coin {
                txid: u.node.txid.clone(),
                vout: u.node.output_index,
                value: u.node.satoshis,
                address: u.node.address.clone(),
                height: u.node.height,
            })
            .collect();
        coins.sort_by(|a, b| b.value.cmp(&a.value).then(a.outpoint_key().cmp(&b.outpoint_key())));
        let mut sn = self.sapling_notes_now();
        sn.sort_by(|a, b| b.value.cmp(&a.value).then(a.nullifier.cmp(&b.nullifier)));
        let mut on = self.orchard_notes_now();
        on.sort_by(|a, b| b.value.cmp(&a.value).then(a.nullifier.cmp(&b.nullifier)));
        // One transaction takes at most this many inputs in total (the session input cap and
        // the largest transaction by size): the largest coins and notes go first.
        let fit = self.inputs_that_fit(
            coins.len() + sn.len() + on.len(),
            target,
            |n| {
                // Spread `n` across the pools in proportion to what is available; the shape
                // only needs the total count's cost (each input is the same size class).
                let t = n.min(coins.len());
                let rest = n - t;
                let s = rest.min(sn.len());
                let o = rest - s;
                crate::shield::Shape {
                    t_inputs: t,
                    sapling_spends: s,
                    orchard_spends: o,
                    orchard_outputs: 1,
                    ..Default::default()
                }
            },
        )?;
        coins.truncate(fit.min(coins.len()));
        let rest = fit.saturating_sub(coins.len());
        sn.truncate(rest.min(sn.len()));
        let rest = rest.saturating_sub(sn.len());
        on.truncate(rest.min(on.len()));
        let total = tx::sum_zat(
            coins
                .iter()
                .map(|c| c.value)
                .chain(sn.iter().map(|n| n.value))
                .chain(on.iter().map(|n| n.value)),
        )?;
        if total == 0 {
            return Err(WalletError::InsufficientFunds {
                needed: 1,
                spendable: 0,
            });
        }
        let shape = crate::shield::Shape {
            t_inputs: coins.len(),
            sapling_spends: sn.len(),
            orchard_spends: on.len(),
            orchard_outputs: 1,
            ..Default::default()
        };
        let fee = crate::shield::zip317_fee(self.data.coin, self.data.network, target, &shape)?;
        if total < fee + tx::DUST {
            return Err(WalletError::InsufficientFunds {
                needed: fee + tx::DUST,
                spendable: total,
            });
        }
        if fee > tx::FEE_CAP {
            return Err(WalletError::FeeCapExceeded {
                fee,
                cap: tx::FEE_CAP,
            });
        }
        let plan = crate::shield::ShieldedPlan {
            t_inputs: coins,
            notes: sn
                .iter()
                .map(|n| crate::shield::NoteRecKey {
                    nullifier: n.nullifier.clone(),
                    value: n.value,
                })
                .collect(),
            orchard_notes: on
                .iter()
                .map(|n| crate::shield::NoteRecKey {
                    nullifier: n.nullifier.clone(),
                    value: n.value,
                })
                .collect(),
            ironwood_notes: vec![],
            recipient: None,
            amount: total - fee,
            more: vec![],
            change: 0,
            fee,
            own_pool: crate::shield::Pool::Ironwood,
        };
        let own = self.own_address(crate::shield::Pool::Ironwood);
        self.make_shielded_preview(&own, plan, "shield", true)
    }

    /// As `preview_shield_from`, into `pool`. API v4.
    pub fn preview_shield_from_to(
        &mut self,
        from: &str,
        pool: crate::shield::Pool,
    ) -> Result<SendPreview> {
        if !self.keys.contains_key(from.trim()) {
            return Err(WalletError::InvalidAddress(format!(
                "{from} is not an address of this wallet"
            )));
        }
        self.shield_impl(Some(from.trim().to_string()), pool, tx::MAX_INPUTS)
    }

    /// Moves Sapling notes into this wallet's own Orchard address (API v4.4): every spendable
    /// Sapling note, largest first, at most `tx::MAX_INPUTS` in one transaction, with no
    /// Sapling output of value and no change (`kind` "move", `own_pool` "orchard"). From the
    /// Testnet's NU2 no transaction may spend a Sapling note, so a Sapling balance not moved
    /// before it can never be spent; this is the way to move it. The transaction expires below
    /// NU2 (`params::sapling_expiry`). Notes it spends are locked once it is signed, so calling
    /// this again (without waiting for a block) moves the next ones;
    /// `balance().shielded_spendable` is 0 once every note is on its way. Refused with
    /// `InsufficientFunds` when there is nothing to move, with `OrchardOnly` from NU2, and
    /// before NU1 (no Orchard yet). Confirm with `confirm_send`, or `sign_send` + `broadcast`.
    pub fn preview_move_to_orchard(&mut self) -> Result<SendPreview> {
        self.require_spend("moving notes needs a spending key")?;
        self.sync_if_auto()?;
        self.check_send_gate()?;
        let plan = self.move_plan(self.spendable_notes())?;
        let own = self.own_address(crate::shield::Pool::Orchard);
        self.make_shielded_preview(&own, plan, "move", true)
    }

    /// Inputs of one pool that one transaction spends at most in this session.
    pub fn input_cap(&self) -> usize {
        self.input_cap
    }

    /// Halves [`Wallet::input_cap`] after a node refused a transaction as too large
    /// (`WalletError::TooLarge`, HTTP 413: it never reached the node), so the next preview spends
    /// fewer inputs. Returns the new cap, or None when it is already 1. Session-only.
    pub fn halve_input_cap(&mut self) -> Option<usize> {
        if self.input_cap <= 1 {
            return None;
        }
        self.input_cap /= 2;
        Some(self.input_cap)
    }

    /// How many of `available` inputs one transaction takes: at most the session's input cap,
    /// and few enough that `shape(n)` stays within zecnerod's largest transaction by
    /// [`crate::shield::estimated_size`].
    fn inputs_that_fit(
        &self,
        available: usize,
        target: u32,
        shape: impl Fn(usize) -> crate::shield::Shape,
    ) -> Result<usize> {
        let mut n = available.min(self.input_cap);
        while n > 1
            && crate::shield::estimated_size(self.data.coin, self.data.network, target, &shape(n))?
                > crate::shield::MAX_TX_BYTES
        {
            n -= 1;
        }
        Ok(n)
    }

    /// The plan of `preview_move_to_orchard` for the next block, over `notes`: the largest of
    /// them that one transaction takes ([`Wallet::input_cap`], and the size of the largest
    /// transaction) into one Orchard output, less the ZIP-317 fee.
    fn move_plan(
        &self,
        mut notes: Vec<crate::sapling::NoteRec>,
    ) -> Result<crate::shield::ShieldedPlan> {
        if !self.sapling_allowed() {
            return Err(WalletError::OrchardOnly(format!(
                "{} {} is Orchard only{}: Sapling notes can no longer be spent, so they cannot be moved",
                self.coin_name(),
                self.data.network,
                self.orchard_only_since()
            )));
        }
        if !self.orchard_active() {
            return Err(self.refuse_orchard_before_nu1("moving to Orchard"));
        }
        notes.sort_by(|a, b| b.value.cmp(&a.value).then(a.nullifier.cmp(&b.nullifier)));
        let target = self.chain_tip() + 1;
        let fit = self.inputs_that_fit(notes.len(), target, |n| crate::shield::Shape {
            sapling_spends: n,
            orchard_outputs: 1,
            ..Default::default()
        })?;
        notes.truncate(fit);
        if notes.is_empty() {
            return Err(WalletError::InsufficientFunds {
                needed: 1,
                spendable: 0,
            });
        }
        let total = tx::sum_zat(notes.iter().map(|n| n.value))?;
        let shape = crate::shield::Shape {
            sapling_spends: notes.len(),
            orchard_outputs: 1,
            ..Default::default()
        };
        let fee = crate::shield::zip317_fee(self.data.coin, self.data.network, target, &shape)?;
        if total < fee + tx::DUST {
            return Err(WalletError::InsufficientFunds {
                needed: fee + tx::DUST,
                spendable: total,
            });
        }
        if fee > tx::FEE_CAP {
            return Err(WalletError::FeeCapExceeded {
                fee,
                cap: tx::FEE_CAP,
            });
        }
        Ok(crate::shield::ShieldedPlan {
            t_inputs: vec![],
            notes: notes
                .iter()
                .map(|n| crate::shield::NoteRecKey {
                    nullifier: n.nullifier.clone(),
                    value: n.value,
                })
                .collect(),
            orchard_notes: vec![],
            ironwood_notes: vec![],
            recipient: None,
            amount: total - fee,
            more: vec![],
            change: 0,
            fee,
            own_pool: crate::shield::Pool::Orchard,
        })
    }

    // Item 44 (design): this path caps inputs by count only (`max_inputs`, `tx::MAX_INPUTS`),
    // not by serialized size. The Ironwood path (`preview_shield_to_ironwood`) sizes its inputs
    // with `inputs_that_fit`. MAX_INPUTS keeps a shield under zecnerod's largest transaction
    // at the usual note sizes; a too-large refusal from the node halves the session cap.
    pub(crate) fn shield_impl(
        &mut self,
        from: Option<String>,
        pool: crate::shield::Pool,
        max_inputs: usize,
    ) -> Result<SendPreview> {
        self.require_spend("shielding needs a spending key")?;
        if pool == crate::shield::Pool::Sapling && !self.sapling_allowed() {
            return Err(self.refuse_sapling_shield());
        }
        self.sync_if_auto()?;
        self.check_send_gate()?;
        // Again for the tip the sync found, which may be past the Orchard-only height.
        if pool == crate::shield::Pool::Sapling && !self.sapling_allowed() {
            return Err(self.refuse_sapling_shield());
        }
        // Ironwood exists only from Nu6.3: a shield into it before that has no pool.
        if pool == crate::shield::Pool::Ironwood && !self.ironwood_active() {
            return Err(WalletError::Refused(
                "Ironwood is not active yet: it starts at Nu6.3".into(),
            ));
        }
        // Before NU1 a shield to Orchard goes to Sapling (the preview's `own_pool` says which),
        // except where there is no Sapling to go to.
        let pool = if pool == crate::shield::Pool::Orchard && !self.orchard_active() {
            crate::shield::Pool::Sapling
        } else {
            pool
        };
        if pool == crate::shield::Pool::Sapling && !self.sapling_allowed() {
            return Err(self.refuse_orchard_before_nu1("shielding"));
        }
        let locked = self.locked();
        let target = self.chain_tip() + 1;
        let mut coins: Vec<Coin> = self
            .data
            .transparent
            .utxos
            .iter()
            .filter(|u| !locked.contains(&format!("{}:{}", u.node.txid, u.node.output_index)))
            .filter(|u| !u.coinbase || target.saturating_sub(u.node.height) >= self.policy().coinbase_maturity())
            .filter(|u| from.as_ref().is_none_or(|f| &u.node.address == f))
            .map(|u| Coin {
                txid: u.node.txid.clone(),
                vout: u.node.output_index,
                value: u.node.satoshis,
                address: u.node.address.clone(),
                height: u.node.height,
            })
            .collect();
        coins.sort_by(|a, b| {
            b.value
                .cmp(&a.value)
                .then(a.outpoint_key().cmp(&b.outpoint_key()))
        });
        coins.truncate(max_inputs.min(self.input_cap).max(1));
        if coins.is_empty() {
            return Err(WalletError::InsufficientFunds {
                needed: 1,
                spendable: 0,
            });
        }
        let total = tx::sum_zat(coins.iter().map(|c| c.value))?;
        let shape = crate::shield::Shape {
            t_inputs: coins.len(),
            sapling_outputs: usize::from(pool == crate::shield::Pool::Sapling),
            // Ironwood shares the Orchard-family output shape (same action and proof).
            orchard_outputs: usize::from(matches!(
                pool,
                crate::shield::Pool::Orchard | crate::shield::Pool::Ironwood
            )),
            ..Default::default()
        };
        let fee = crate::shield::zip317_fee(self.data.coin, self.data.network, target, &shape)?;
        if total < fee + tx::DUST {
            return Err(WalletError::InsufficientFunds {
                needed: fee + tx::DUST,
                spendable: total,
            });
        }
        if fee > tx::FEE_CAP {
            return Err(WalletError::FeeCapExceeded {
                fee,
                cap: tx::FEE_CAP,
            });
        }
        let plan = crate::shield::ShieldedPlan {
            t_inputs: coins,
            notes: vec![],
            orchard_notes: vec![],
            ironwood_notes: vec![],
            recipient: None,
            amount: total - fee,
            more: vec![],
            change: 0,
            fee,
            own_pool: pool,
        };
        let own = self.own_address(pool);
        self.make_shielded_preview(&own, plan, "shield", true)
    }

    /// The wallet's internal (change) address in `pool`, as shown in previews.
    fn own_address(&self, pool: crate::shield::Pool) -> String {
        match pool {
            crate::shield::Pool::Sapling => self
                .view
                .sapling_change_address()
                .map(|a| crate::sapling::encode_address(self.data.coin, self.data.network, &a))
                .unwrap_or_default(),
            // Ironwood shares Orchard keys and addresses (ZIP 229): same change address.
            crate::shield::Pool::Orchard | crate::shield::Pool::Ironwood => self
                .view
                .orchard_change_address()
                .and_then(|a| {
                    crate::orchard_pool::encode_orchard_only(self.data.coin, self.data.network, &a).ok()
                })
                .unwrap_or_default(),
        }
    }

    fn parse_recipient(&self, to: &str, memo: Option<&str>) -> Result<crate::shield::Recipient> {
        let to = to.trim();
        let memo_hex = || -> Result<String> {
            let memo_bytes = match memo.filter(|m| !m.is_empty()) {
                Some(m) => {
                    let memo: zcash_protocol::memo::Memo = m.parse().map_err(|_| {
                        WalletError::InvalidAmount("memo is longer than 512 bytes".into())
                    })?;
                    zcash_protocol::memo::MemoBytes::from(memo)
                }
                None => zcash_protocol::memo::MemoBytes::empty(),
            };
            Ok(hex::encode(memo_bytes.as_array()))
        };
        if crate::sapling::decode_address(self.data.coin, self.data.network, to).is_some() {
            if !self.sapling_allowed() {
                return Err(self.refuse_sapling_recipient(to));
            }
            return Ok(crate::shield::Recipient::Sapling {
                address: to.to_string(),
                memo_hex: memo_hex()?,
            });
        }
        // A unified address (ZIP-316): pay its Orchard receiver, else its Sapling receiver,
        // else its transparent one. Without Sapling, only its Orchard receiver.
        if let Some(r) = crate::orchard_pool::decode_unified(self.data.coin, self.data.network, to)? {
            if r.orchard.is_some() {
                return Ok(crate::shield::Recipient::Orchard {
                    address: to.to_string(),
                    memo_hex: memo_hex()?,
                });
            }
            if let Some(sa) = r.sapling {
                if !self.sapling_allowed() {
                    return Err(self.refuse_sapling_recipient(to));
                }
                return Ok(crate::shield::Recipient::Sapling {
                    address: crate::sapling::encode_address(self.data.coin, self.data.network, &sa),
                    memo_hex: memo_hex()?,
                });
            }
            if memo.is_some_and(|m| !m.is_empty()) {
                return Err(WalletError::InvalidAddress(
                    "a memo needs a shielded recipient".into(),
                ));
            }
            let t = match (r.p2pkh, r.p2sh) {
                (Some(h), _) => keys::encode_p2pkh(self.data.coin, self.data.network, &h),
                (None, Some(h)) => {
                    let mut v =
                        zcash_protocol::consensus::NetworkConstants::b58_script_address_prefix(
                            &crate::params::ZcashParams::new(self.data.coin, self.data.network),
                        )
                        .to_vec();
                    v.extend_from_slice(&h);
                    bs58::encode(v).with_check().into_string()
                }
                (None, None) => {
                    return Err(WalletError::InvalidAddress(format!(
                        "{to} has no receiver this wallet can pay"
                    )))
                }
            };
            if self.shielded_only() {
                return Err(self.refuse_transparent_recipient(to));
            }
            return Ok(crate::shield::Recipient::Transparent(t));
        }
        // Not Sapling: must be a transparent address of this network (the parser refuses
        // unified/Orchard and other networks with a clear error).
        keys::parse_destination(self.data.coin, self.data.network, to)?;
        if self.shielded_only() {
            return Err(self.refuse_transparent_recipient(to));
        }
        if memo.is_some_and(|m| !m.is_empty()) {
            return Err(WalletError::InvalidAddress(
                "a memo needs a shielded (Sapling or unified) recipient".into(),
            ));
        }
        Ok(crate::shield::Recipient::Transparent(to.to_string()))
    }

    /// Largest-first selection over shielded notes (the recipient's pool first, then the
    /// other pool), then transparent coins, with the ZIP-317 fee of the resulting shape.
    /// Orchard and Ironwood notes form one shielded set: each is tagged with its pool and
    /// a transaction may spend both (two bundles, one anchor each).
    fn select_shielded(
        &self,
        coins: &[Coin],
        notes: &[crate::sapling::NoteRec],
        onotes: &[crate::orchard_pool::OrchardNoteRec],
        inotes: &[crate::orchard_pool::OrchardNoteRec],
        recipient: Option<crate::shield::Recipient>,
        amount: u64,
    ) -> Result<crate::shield::ShieldedPlan> {
        let recipient =
            recipient.ok_or_else(|| WalletError::Internal("a send needs a recipient".into()))?;
        self.select_shielded_payments(
            coins,
            notes,
            onotes,
            inotes,
            vec![crate::shield::PlannedPayment { recipient, amount }],
        )
    }

    /// As `select_shielded`, for one or more payments.
    fn select_shielded_payments(
        &self,
        coins: &[Coin],
        notes: &[crate::sapling::NoteRec],
        onotes: &[crate::orchard_pool::OrchardNoteRec],
        inotes: &[crate::orchard_pool::OrchardNoteRec],
        payments: Vec<crate::shield::PlannedPayment>,
    ) -> Result<crate::shield::ShieldedPlan> {
        use crate::shield::{Pool, Recipient};
        for p in &payments {
            if p.amount < tx::DUST {
                return Err(WalletError::AmountBelowDust {
                    amount: p.amount,
                    dust: tx::DUST,
                });
            }
        }
        // Above the supply no transaction can carry it, and adding the fee could overflow.
        let amount = payments
            .iter()
            .try_fold(0u64, |s, p| s.checked_add(p.amount))
            .filter(|a| *a <= zcash_protocol::value::MAX_MONEY)
            .ok_or_else(|| {
                WalletError::InvalidAmount(
                    "the payments add up to more than the money supply".into(),
                )
            })?;
        let target = self.chain_tip() + 1;
        let t_out = payments
            .iter()
            .filter(|p| matches!(p.recipient, Recipient::Transparent(_)))
            .count();
        if t_out > 0 && self.shielded_only() {
            return Err(self.refuse_transparent_recipient("a transparent recipient"));
        }
        let pays_orchard = payments
            .iter()
            .any(|p| matches!(p.recipient, Recipient::Orchard { .. }));
        let pays_sapling = payments
            .iter()
            .any(|p| matches!(p.recipient, Recipient::Sapling { .. }));
        // Orchard notes first when paying Orchard and not Sapling: that keeps value inside
        // one pool where it can.
        let orchard_first = pays_orchard && !pays_sapling;
        // What the wallet holds, before the inputs are cut to `input_cap`: the balance an
        // "insufficient funds" error reports.
        let available = tx::sum_zat(
            coins
                .iter()
                .map(|c| c.value)
                .chain(notes.iter().map(|n| n.value))
                .chain(onotes.iter().map(|n| n.value))
                .chain(inotes.iter().map(|n| n.value)),
        )?;
        let mut cs = coins.to_vec();
        cs.sort_by(|a, b| {
            b.value
                .cmp(&a.value)
                .then(a.outpoint_key().cmp(&b.outpoint_key()))
        });
        cs.truncate(self.input_cap);
        let mut ns = notes.to_vec();
        ns.sort_by(|a, b| b.value.cmp(&a.value).then(a.nullifier.cmp(&b.nullifier)));
        ns.truncate(self.input_cap);
        // Orchard and Ironwood notes are one spendable set, tagged by pool: a payment may
        // spend both in one transaction (two bundles, one anchor each).
        #[derive(Clone)]
        enum ShNote {
            Orchard(crate::orchard_pool::OrchardNoteRec),
            Ironwood(crate::orchard_pool::OrchardNoteRec),
        }
        impl ShNote {
            fn value(&self) -> u64 {
                match self {
                    ShNote::Orchard(n) | ShNote::Ironwood(n) => n.value,
                }
            }
            fn nullifier(&self) -> &str {
                match self {
                    ShNote::Orchard(n) | ShNote::Ironwood(n) => &n.nullifier,
                }
            }
        }
        let mut os: Vec<ShNote> = onotes
            .iter()
            .cloned()
            .map(ShNote::Orchard)
            .chain(inotes.iter().cloned().map(ShNote::Ironwood))
            .collect();
        os.sort_by(|a, b| b.value().cmp(&a.value()).then(a.nullifier().cmp(b.nullifier())));
        os.truncate(self.input_cap);
        let mut plan = crate::shield::ShieldedPlan {
            t_inputs: vec![],
            notes: vec![],
            orchard_notes: vec![],
            ironwood_notes: vec![],
            recipient: None,
            amount: 0,
            more: vec![],
            change: 0,
            fee: 0,
            own_pool: Pool::Sapling,
        };
        {
            let mut it = payments.clone().into_iter();
            let first = it
                .next()
                .ok_or_else(|| WalletError::Internal("a send needs a recipient".into()))?;
            plan.recipient = Some(first.recipient);
            plan.amount = first.amount;
            plan.more = it.collect();
        }
        let mut total = 0u64;
        let mut ci = cs.into_iter();
        let mut ni = ns.into_iter();
        let mut oi = os.into_iter();
        let net = self.data.network;
        loop {
            // Change goes where the spent shielded value came from: Orchard if any Orchard
            // note is spent, or if no Sapling note is spent and Orchard is paid. Always
            // Orchard where the network has no Sapling, or will have none from NU2.
            plan.own_pool = if !self.sapling_change()
                || !plan.orchard_notes.is_empty()
                || !plan.ironwood_notes.is_empty()
                || (plan.notes.is_empty() && pays_orchard)
            {
                Pool::Orchard
            } else {
                Pool::Sapling
            };
            plan.change = 0;
            let fee_nochange = crate::shield::zip317_fee(self.data.coin, net, target, &plan.shape())?;
            plan.change = 1;
            let fee_change = crate::shield::zip317_fee(self.data.coin, net, target, &plan.shape())?;
            plan.change = 0;
            if !plan.t_inputs.is_empty()
                || !plan.notes.is_empty()
                || !plan.orchard_notes.is_empty()
                || !plan.ironwood_notes.is_empty()
            {
                if total == amount + fee_nochange {
                    return self.finish_shielded(plan, 0, fee_nochange);
                }
                // A change note of any value: notes have no dust rule, and the fee stays ZIP-317.
                if total > amount + fee_change {
                    let change = total - amount - fee_change;
                    return self.finish_shielded(plan, change, fee_change);
                }
                // The remainder is more than the fee without change but does not pay for the
                // change output: take another input.
            }
            let next_o = |oi: &mut std::vec::IntoIter<ShNote>,
                          plan: &mut crate::shield::ShieldedPlan,
                          total: &mut u64| {
                oi.next().map(|n| {
                    let key = |x: &crate::orchard_pool::OrchardNoteRec| crate::shield::NoteRecKey {
                        nullifier: x.nullifier.clone(),
                        value: x.value,
                    };
                    match &n {
                        ShNote::Orchard(x) => {
                            *total += x.value;
                            plan.orchard_notes.push(key(x));
                        }
                        ShNote::Ironwood(x) => {
                            *total += x.value;
                            plan.ironwood_notes.push(key(x));
                        }
                    }
                })
            };
            let next_s = |ni: &mut std::vec::IntoIter<crate::sapling::NoteRec>,
                          plan: &mut crate::shield::ShieldedPlan,
                          total: &mut u64| {
                ni.next().map(|n| {
                    *total += n.value;
                    plan.notes.push(crate::shield::NoteRecKey {
                        nullifier: n.nullifier.clone(),
                        value: n.value,
                    });
                })
            };
            let took = if orchard_first {
                next_o(&mut oi, &mut plan, &mut total)
                    .or_else(|| next_s(&mut ni, &mut plan, &mut total))
            } else {
                next_s(&mut ni, &mut plan, &mut total)
                    .or_else(|| next_o(&mut oi, &mut plan, &mut total))
            };
            if took.is_none() {
                if let Some(c) = ci.next() {
                    total += c.value;
                    plan.t_inputs.push(c);
                } else if total > amount + fee_nochange {
                    return Err(tx::change_unaffordable(
                        total - amount - fee_nochange,
                        amount + fee_change + 1 - total,
                    ));
                } else {
                    return Err(WalletError::InsufficientFunds {
                        needed: amount + fee_change,
                        spendable: available,
                    });
                }
            }
        }
    }

    fn finish_shielded(
        &self,
        mut plan: crate::shield::ShieldedPlan,
        change: u64,
        fee: u64,
    ) -> Result<crate::shield::ShieldedPlan> {
        if fee > tx::FEE_CAP {
            return Err(WalletError::FeeCapExceeded {
                fee,
                cap: tx::FEE_CAP,
            });
        }
        plan.change = change;
        plan.fee = fee;
        Ok(plan)
    }

    /// Drops previews past `PREVIEW_TTL_SECS` (the age `sign_send` refuses them at), so an
    /// abandoned preview does not stay in memory for the life of the session.
    fn sweep_previews(&mut self) {
        let t = now();
        self.previews
            .retain(|_, st| t.saturating_sub(st.created) <= PREVIEW_TTL_SECS);
    }

    fn make_shielded_preview(
        &mut self,
        to: &str,
        plan: crate::shield::ShieldedPlan,
        kind: &str,
        is_sweep: bool,
    ) -> Result<SendPreview> {
        self.require_spend("sending needs a spending key")?;
        self.sweep_previews();
        let mut idb = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut idb);
        let target_height = self.chain_tip() + 1;
        let memo = match &plan.recipient {
            Some(crate::shield::Recipient::Sapling { memo_hex, .. })
            | Some(crate::shield::Recipient::Orchard { memo_hex, .. }) => {
                crate::sapling::memo_text(memo_hex)
            }
            _ => None,
        };
        let change_address = (plan.change > 0).then(|| self.own_address(plan.own_pool));
        let own_pool = match plan.own_pool {
            crate::shield::Pool::Sapling => "sapling",
            crate::shield::Pool::Orchard => "orchard",
            crate::shield::Pool::Ironwood => "ironwood",
        };
        let preview = SendPreview {
            id: hex::encode(idb),
            to: to.trim().to_string(),
            amount: plan.paid(),
            fee: plan.fee,
            change: plan.change,
            change_address,
            inputs: plan.t_inputs.len() as u32,
            // Ironwood notes are spent in their own bundle (ZIP 258): count them
            // too, or a ZEC send from Ironwood under-reports its input total.
            total_in: tx::sum_zat(
                plan.t_inputs
                    .iter()
                    .map(|c| c.value)
                    .chain(plan.notes.iter().map(|n| n.value))
                    .chain(plan.orchard_notes.iter().map(|n| n.value))
                    .chain(plan.ironwood_notes.iter().map(|n| n.value)),
            )?,
            dust_added_to_fee: 0,
            is_sweep,
            expiry_height: self.shielded_expiry_for(target_height, &plan)?,
            kind: kind.to_string(),
            memo,
            notes: (plan.notes.len() + plan.orchard_notes.len() + plan.ironwood_notes.len())
                as u32,
            orchard_notes: plan.orchard_notes.len() as u32,
            own_pool: own_pool.into(),
            recipients: vec![],
        };
        self.previews.insert(
            preview.id.clone(),
            PreviewState {
                preview: preview.clone(),
                kind: PlanKind::Shielded(plan),
                created: now(),
                target_height,
            },
        );
        Ok(preview)
    }

    fn make_preview(
        &mut self,
        to: &str,
        dest: keys::Destination,
        plan: Plan,
        is_sweep: bool,
    ) -> Result<SendPreview> {
        self.require_spend("sending needs a spending key")?;
        self.sweep_previews();
        tx::check_plan(&plan)?;
        // Checked again after the sync that every caller runs: the tip decides.
        if self.shielded_only() {
            return Err(self.refuse_transparent_recipient(to.trim()));
        }
        let expiry_height = self.expiry_for(self.chain_tip() + 1, true)?;
        // Change address: the next unused internal index. It is derived and persisted in
        // confirm_send before broadcasting.
        let (change_address, change_index) = if plan.change > 0 {
            let i = self.data.next_internal;
            let seed = self.seed()?;
            let sk = keys::derive_secret(self.data.coin, self.data.network, &seed[..], Chain::Internal, i)?;
            (Some(keys::address_of(self.data.coin, self.data.network, &sk)), Some(i))
        } else {
            (None, None)
        };
        let mut idb = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut idb);
        let target_height = self.chain_tip() + 1;
        let preview = SendPreview {
            id: hex::encode(idb),
            to: to.trim().to_string(),
            amount: plan.amount,
            fee: plan.fee,
            change: plan.change,
            change_address,
            inputs: plan.inputs.len() as u32,
            total_in: tx::sum_zat(plan.inputs.iter().map(|c| c.value))?,
            dust_added_to_fee: plan.dust_added_to_fee,
            is_sweep,
            expiry_height,
            kind: "transparent".into(),
            memo: None,
            notes: 0,
            orchard_notes: 0,
            own_pool: String::new(),
            recipients: vec![],
        };
        self.previews.insert(
            preview.id.clone(),
            PreviewState {
                preview: preview.clone(),
                kind: PlanKind::Transparent {
                    plan,
                    dest,
                    change_index,
                },
                created: now(),
                target_height,
            },
        );
        Ok(preview)
    }

    /// Signs and broadcasts exactly the previewed transaction: `sign_send`, then
    /// `broadcast`.
    pub fn confirm_send(&mut self, preview: &SendPreview) -> Result<SentTransaction> {
        let signed = self.sign_send(preview)?;
        self.broadcast(&signed)
    }

    /// Signs and broadcasts the preview with this id (API v4.5): the id is what
    /// the preview call returned, so the broadcast is exactly the transaction
    /// the user approved. Unknown or stale id -> `PreviewStale`, and an
    /// ambiguous broadcast -> `BroadcastOutcomeUnknown` (do not retry).
    pub fn confirm_send_by_id(&mut self, preview_id: &str) -> Result<SentTransaction> {
        let preview = self
            .previews
            .get(preview_id)
            .map(|st| st.preview.clone())
            .ok_or_else(|| WalletError::PreviewStale("unknown preview id".into()))?;
        self.confirm_send(&preview)
    }

    /// Signs exactly the previewed transaction and records it as pending in the wallet file,
    /// which locks its inputs, but does not broadcast it (API v2.4). A caller that must
    /// record the txid before anything leaves the machine (a pool's payout ledger) stores
    /// the result, then calls `broadcast`. A signed transaction that is never broadcast
    /// unlocks its inputs once the tip passes its expiry height.
    pub fn sign_send(&mut self, preview: &SendPreview) -> Result<SignedTransaction> {
        self.require_spend("signing needs a spending key")?;
        let (modified, expired) = {
            let st = self
                .previews
                .get(&preview.id)
                .ok_or_else(|| WalletError::PreviewStale("unknown preview id".into()))?;
            (
                st.preview != *preview,
                now().saturating_sub(st.created) > PREVIEW_TTL_SECS,
            )
        };
        if modified {
            self.previews.remove(&preview.id);
            return Err(WalletError::PreviewStale("preview was modified".into()));
        }
        if expired {
            self.previews.remove(&preview.id);
            return Err(WalletError::PreviewStale(
                "preview older than 10 minutes".into(),
            ));
        }
        // A failed sync or send gate decides nothing about the preview: a dropped
        // sync leaves it usable, so the caller can retry without previewing again.
        // From here on the attempt uses the preview up.
        self.sync_if_auto()?;
        self.check_send_gate()?;
        let st = self
            .previews
            .remove(&preview.id)
            .ok_or_else(|| WalletError::PreviewStale("unknown preview id".into()))?;
        let (raw, txid, pending) = match st.kind {
            PlanKind::Pq { plan, dest, change_index } => {
                let target = (self.chain_tip() + 1).max(st.target_height);
                let expiry = st.preview.expiry_height;
                if self.expiry_for(target, true)? < expiry || !self.pq_receive_available() {
                    return Err(WalletError::PreviewStale("PQ spend is no longer valid; preview it again".into()));
                }
                tx::pq::check_branch(self.data.coin, self.data.network, target, expiry)?;
                let locked = self.locked();
                if !plan.inputs.iter().all(|c| self.pq_spendable_coins().contains(c)
                    && !locked.contains(&tx::pq::lock_key(c))) {
                    return Err(WalletError::PreviewStale("a PQ input was spent or is locked".into()));
                }
                let point = self.data.sapling.as_ref().and_then(|s| s.tip.as_ref())
                    .ok_or_else(|| WalletError::PreviewStale("missing PQ checkpoint".into()))?;
                let rpc = Rpc::new(self.data.rpc.clone())?;
                if point.height != self.chain_tip()
                    || rpc.block_count()? != point.height
                    || rpc.block_hash(point.height)? != point.block_hash
                {
                    return Err(WalletError::PreviewStale("PQ checkpoint is not at the node tip; sync again".into()));
                }
                let seed = self.seed()?;
                let (signer, public_key) = crate::viewkey::ViewingKeys::seed_pq_signer(self.data.network, &seed[..])?;
                for coin in &plan.inputs {
                    let prev = rpc.raw_transaction_verbose(&tx::pq::prev_txid(coin))?;
                    let raw = prev.get("hex").and_then(|v| v.as_str())
                        .and_then(|s| hex::decode(s).ok())
                        .ok_or_else(|| WalletError::Refused("node did not return the full PQ previous transaction".into()))?;
                    tx::pq::check_prevout(coin, &public_key, &raw)?;
                }
                let change_dest = if plan.change > 0 {
                    if self.data.next_internal != change_index {
                        return Err(WalletError::PreviewStale("change index moved".into()));
                    }
                    let (_, addr) = self.derive_next(Chain::Internal)?;
                    if Some(&addr) != st.preview.change_address.as_ref() {
                        return Err(WalletError::Internal("PQ change address mismatch".into()));
                    }
                    Some(keys::parse_destination(self.data.coin, self.data.network, &addr)?.to_transparent())
                } else {
                    None
                };
                let signed = tx::pq::sign(&plan, &signer, &public_key, &dest.to_transparent(), change_dest, target, expiry)?;
                let pending = PendingTx {
                    txid: signed.txid.clone(),
                    inputs: plan.inputs.iter().map(tx::pq::lock_key).collect(),
                    to: st.preview.to.clone(),
                    amount: plan.amount,
                    fee: plan.fee,
                    change: plan.change,
                    change_address: st.preview.change_address.clone(),
                    expiry_height: expiry,
                    created: now(),
                    nullifiers: vec![],
                    shielded_change: 0,
                    orchard_change: 0,
                    ironwood_change: 0,
                    raw_hex: String::new(),
                };
                (signed.raw, signed.txid, pending)
            }
            PlanKind::Transparent {
                plan,
                dest,
                change_index,
            } => {
                // The transparent-to-transparent path does not exist on a shielded-only network.
                if self.shielded_only() {
                    return Err(WalletError::ShieldedOnly(
                        "transparent-to-transparent payments are not allowed on this network"
                            .into(),
                    ));
                }
                let available: HashSet<String> = self
                    .spendable_coins()
                    .iter()
                    .map(Coin::outpoint_key)
                    .collect();
                if !plan
                    .inputs
                    .iter()
                    .all(|c| available.contains(&c.outpoint_key()))
                {
                    return Err(WalletError::PreviewStale(
                        "an input was spent or is no longer spendable".into(),
                    ));
                }
                // Persist the change address before anything leaves the wallet.
                let change_hash = if let Some(ci) = change_index {
                    if self.data.next_internal != ci {
                        return Err(WalletError::PreviewStale("change index moved".into()));
                    }
                    let (_, addr) = self.derive_next(Chain::Internal)?;
                    if Some(&addr) != st.preview.change_address.as_ref() {
                        return Err(WalletError::Internal("change address mismatch".into()));
                    }
                    self.save()?;
                    Some(keys::hash160(&keys::pubkey_of(&self.keys[&addr].sk)))
                } else {
                    None
                };
                let target = self.chain_tip() + 1;
                let expiry = self.expiry_for(target.max(st.target_height), true)?;
                let keys = &self.keys;
                let signed = tx::build_and_sign(
                    self.data.coin,
                    self.data.network,
                    target.max(st.target_height),
                    expiry,
                    &plan,
                    &dest,
                    change_hash,
                    &|a: &str| keys.get(a).map(|k| k.sk),
                )?;
                let p = PendingTx {
                    txid: signed.txid.clone(),
                    inputs: plan.inputs.iter().map(Coin::outpoint_key).collect(),
                    to: st.preview.to.clone(),
                    amount: plan.amount,
                    fee: plan.fee,
                    change: plan.change,
                    change_address: st.preview.change_address.clone(),
                    expiry_height: expiry,
                    created: now(),
                    nullifiers: vec![],
                    shielded_change: 0,
                    orchard_change: 0,
                    ironwood_change: 0,
                    // Kept for a re-broadcast only once the caller broadcasts it.
                    raw_hex: String::new(),
                };
                (signed.raw, signed.txid, p)
            }
            PlanKind::Shielded(plan) => {
                // Inputs must still be there: transparent coins unspent and unlocked,
                // notes unspent and unlocked.
                let locked = self.locked();
                let utxo_keys: HashSet<String> = self
                    .data
                    .transparent
                    .utxos
                    .iter()
                    .map(|u| format!("{}:{}", u.node.txid, u.node.output_index))
                    .collect();
                if !plan.t_inputs.iter().all(|c| {
                    utxo_keys.contains(&c.outpoint_key()) && !locked.contains(&c.outpoint_key())
                }) {
                    return Err(WalletError::PreviewStale(
                        "an input was spent or is no longer spendable".into(),
                    ));
                }
                let notes = self.spendable_notes();
                let onotes = self.spendable_orchard_notes();
                let inotes = self.spendable_ironwood_notes();
                if !plan
                    .notes
                    .iter()
                    .all(|k| notes.iter().any(|n| n.nullifier == k.nullifier))
                    || !plan
                        .orchard_notes
                        .iter()
                        .all(|k| onotes.iter().any(|n| n.nullifier == k.nullifier))
                    || !plan
                        .ironwood_notes
                        .iter()
                        .all(|k| inotes.iter().any(|n| n.nullifier == k.nullifier))
                {
                    return Err(WalletError::PreviewStale(
                        "a shielded note was spent or is no longer spendable".into(),
                    ));
                }
                let target = (self.chain_tip() + 1).max(st.target_height);
                if plan_uses_orchard(&plan) && !self.policy().orchard_at(target) {
                    return Err(self.refuse_orchard_before_nu1("this payment"));
                }
                let sapling_allowed = self.sapling_allowed();
                if plan_uses_sapling(&plan) && !sapling_allowed {
                    return Err(WalletError::OrchardOnly(format!(
                        "this payment spends or creates a Sapling note, and {} {} is Orchard only{}; preview it again",
                        self.coin_name(),
                        self.data.network,
                        self.orchard_only_since()
                    )));
                }
                let expiry = self.shielded_expiry_for(target, &plan)?;
                // Ironwood notes can only be spent in their own bundle, and that pool
                // exists only from Nu6.3 on ZEC (ZIP 258). Re-check at the signing target:
                // a tip move or policy change since the preview must not build a bundle
                // for a pool that is not active there. (No-op for Zecnero, which has no
                // Ironwood at any height.)
                if !plan.ironwood_notes.is_empty()
                    && !crate::params::CoinPolicy::new(self.data.coin, self.data.network)
                        .ironwood_at(target)
                {
                    return Err(WalletError::OrchardOnly(
                        "this payment spends Ironwood notes, which start at the NU6.3 (Ironwood) activation; preview it again".into(),
                    ));
                }
                // Set by `from_data` for every wallet that holds a Sapling state.
                let state = self.data.sapling.as_ref().expect("set");
                let anchor = state.anchor()?;
                let orchard_anchor = state.orchard_anchor()?;
                // Ironwood is active at the target from Nu6.3: pass its anchor so
                // shield::build puts new shielded value there (Orchard spend-only).
                let ironwood_anchor = if crate::params::CoinPolicy::new(self.data.coin, self.data.network)
                    .ironwood_at(target)
                {
                    Some(state.ironwood_anchor()?)
                } else {
                    None
                };
                let (Some(skeys), Some(okeys)) = (&self.sapling_keys, &self.orchard_keys) else {
                    return Err(WalletError::WatchOnly("no spending key".into()));
                };
                // Only Sapling spends and outputs need the Sapling parameters, which a wallet
                // without them downloads: an Orchard payment, as every one on Mainnet is, does not.
                let prover = plan_uses_sapling(&plan)
                    .then(crate::sapling::load_prover)
                    .transpose()?;
                let keys = &self.keys;
                let built = crate::shield::build(
                    self.data.coin,
                    self.data.network,
                    target,
                    expiry,
                    sapling_allowed,
                    &plan,
                    &notes,
                    anchor,
                    &onotes,
                    orchard_anchor,
                    &inotes,
                    ironwood_anchor,
                    skeys,
                    okeys,
                    &|a: &str| keys.get(a).map(|k| k.sk),
                    prover.as_ref(),
                )?;
                let p = PendingTx {
                    txid: built.txid.clone(),
                    inputs: plan.t_inputs.iter().map(Coin::outpoint_key).collect(),
                    to: st.preview.to.clone(),
                    amount: plan.amount,
                    fee: plan.fee,
                    change: 0,
                    change_address: None,
                    expiry_height: built.expiry_height,
                    created: now(),
                    nullifiers: plan
                        .notes
                        .iter()
                        .chain(&plan.orchard_notes)
                        .chain(&plan.ironwood_notes)
                        .map(|n| n.nullifier.clone())
                        .collect(),
                    // A shield's whole amount lands in our own address in `own_pool`.
                    shielded_change: if plan.own_pool == crate::shield::Pool::Sapling {
                        plan.to_self()
                    } else {
                        0
                    },
                    // Where shielded change lands (ZIP 258): from Nu6.3 (Ironwood
                    // active at the target) every new shielded output, change
                    // included, is an Ironwood action, so record it there; before
                    // that it is an Orchard note.
                    orchard_change: if matches!(
                        plan.own_pool,
                        crate::shield::Pool::Orchard | crate::shield::Pool::Ironwood
                    ) && !crate::params::CoinPolicy::new(self.data.coin, self.data.network)
                        .ironwood_at(target)
                    {
                        plan.to_self()
                    } else {
                        0
                    },
                    ironwood_change: if matches!(
                        plan.own_pool,
                        crate::shield::Pool::Orchard | crate::shield::Pool::Ironwood
                    ) && crate::params::CoinPolicy::new(self.data.coin, self.data.network)
                        .ironwood_at(target)
                    {
                        plan.to_self()
                    } else {
                        0
                    },
                    raw_hex: String::new(),
                };
                (built.raw, built.txid, p)
            }
        };
        // Record as pending first so a crash after broadcast never double-spends.
        let expiry_height = pending.expiry_height;
        let pending_txid = pending.txid.clone();
        self.data.pending.push(pending);
        if let Err(e) = self.save() {
            // Nothing was broadcast: the send is dropped, so its inputs are free again.
            self.data.pending.retain(|p| p.txid != pending_txid);
            return Err(e);
        }
        Ok(SignedTransaction {
            txid,
            raw_hex: hex::encode(&raw),
            expiry_height,
            preview: st.preview,
        })
    }

    /// Broadcasts a transaction from `sign_send` (API v2.4). If the node rejects it, its
    /// inputs are unlocked again, as `confirm_send` always did.
    pub fn broadcast(&mut self, signed: &SignedTransaction) -> Result<SentTransaction> {
        // Saved before it can reach the node, so a crash after sending still leaves it for a
        // sync to broadcast again.
        if self.keep_for_rebroadcast(signed) {
            self.save()?;
        }
        let result = signed.send(&self.data.rpc);
        // The broadcast has already happened: a save error must not hide its txid from the caller.
        if let Err(e) = self.record_broadcast(signed, &result) {
            eprintln!("warning: could not save broadcast state for {}: {e}", signed.txid);
        }
        result.map(|txid| SentTransaction {
            txid,
            preview: signed.preview.clone(),
        })
    }

    /// Applies the outcome of [`SignedTransaction::send`]: a transaction the node
    /// definitely rejected (a JSON-RPC error), or that never reached it (HTTP 413, too large),
    /// is dropped from pending so its inputs are free again. Any other outcome keeps it pending: it may have reached the network, and
    /// later syncs settle it (mined, or expired and not in the mempool) and broadcast it again
    /// while the node has dropped it. API v3.
    pub fn record_broadcast(
        &mut self,
        signed: &SignedTransaction,
        result: &Result<String>,
    ) -> Result<()> {
        if let Err(WalletError::Rpc { .. } | WalletError::TooLarge(_)) = result {
            self.data.pending.retain(|p| p.txid != signed.txid);
            self.save()?;
        } else if self.keep_for_rebroadcast(signed) {
            self.save()?;
        }
        Ok(())
    }

    /// Stores the signed transaction with its pending send, so that a sync broadcasts it again
    /// when the node has dropped it (`SyncJob::run`). Only for a send its caller broadcast: one
    /// that is signed and never broadcast must never leave the wallet (API v2.4). Returns
    /// whether anything changed.
    pub(crate) fn keep_for_rebroadcast(&mut self, signed: &SignedTransaction) -> bool {
        match self
            .data
            .pending
            .iter_mut()
            .find(|p| p.txid == signed.txid && p.raw_hex.is_empty())
        {
            Some(p) => {
                p.raw_hex = signed.raw_hex.clone();
                true
            }
            None => false,
        }
    }

    /// Records a swap (Trocador / SageSwap) in the encrypted swap sidecar next to
    /// the wallet file (see `swap::save_sidecar`). The swap records deliberately do
    /// NOT go into the wallet file: it holds only wallet data, so provider names,
    /// swap ids and deposit addresses can never make it larger or break it, and
    /// every status refresh does not rewrite and re-encrypt the whole wallet.
    /// Upsert by swap id.
    /// Refuses to write when the existing sidecar cannot be read, so a damaged file is
    /// never replaced by a store holding only the new swap.
    pub fn record_swap(&mut self, swap: crate::swap::Swap) -> Result<()> {
        let mut store = crate::swap::try_load_sidecar(&self.path, &self.passphrase)?;
        self.merge_legacy_swaps(&mut store);
        store.upsert(swap);
        crate::swap::save_sidecar(
            &self.path,
            self.data.coin,
            self.data.network,
            &self.passphrase,
            &store,
        )
    }

    /// All swaps recorded in the swap sidecar (newest last).
    pub fn list_swaps(&self) -> Vec<crate::swap::Swap> {
        self.swap_store().swaps
    }

    /// The swap store for this wallet: the sidecar file, plus any records still
    /// present in the wallet file from before the sidecar existed (read once,
    /// then dropped on the next save).
    fn swap_store(&self) -> crate::swap::SwapStore {
        let mut store = crate::swap::load_sidecar(&self.path, &self.passphrase);
        self.merge_legacy_swaps(&mut store);
        store
    }

    fn merge_legacy_swaps(&self, store: &mut crate::swap::SwapStore) {
        for old in &self.data.exchange.swaps {
            if store.get(&old.id).is_none() {
                store.swaps.push(old.clone());
            }
        }
    }
}

impl SignedTransaction {
    /// Broadcasts through the node in `rpc`, without touching the wallet, so a caller can
    /// do it without holding the wallet's lock; pass the result to
    /// [`Wallet::record_broadcast`]. "Already in the mempool" counts as success, and the
    /// request is never repeated once it may have reached the node. API v3.
    pub fn send(&self, rpc: &RpcConfig) -> Result<String> {
        match Rpc::new(rpc.clone())?.send_raw_transaction(&self.raw_hex, &self.txid) {
            Ok(t) => {
                if t != self.txid {
                    // The node accepted a transaction with another txid: ours may be out there
                    // too, so the caller must not retry.
                    return Err(WalletError::BroadcastOutcomeUnknown {
                        txid: self.txid.clone(),
                        detail: format!("node returned txid {t}, expected {}", self.txid),
                    });
                }
                Ok(t)
            }
            // The node answered and rejected the transaction (an RPC error, or
            // HTTP 413 too large): it definitely did NOT accept it, so a retry is
            // safe and the caller sees the normal error.
            Err(e @ (WalletError::Rpc { .. } | WalletError::TooLarge(_))) => Err(e),
            // A transport failure (timeout, dropped connection, unreadable reply)
            // means we cannot know whether the node accepted the transaction
            // before the connection broke. Report it as outcome-unknown so the
            // caller does NOT retry (a retry could pay twice); the transaction is
            // already kept for rebroadcast and a sync will settle it.
            Err(e) => Err(WalletError::BroadcastOutcomeUnknown {
                txid: self.txid.clone(),
                detail: e.to_string(),
            }),
        }
    }
}

pub fn node_status(rpc_cfg: &RpcConfig, network: Network) -> NodeStatus {
    node_status_for(crate::params::ZcashCoin::Zecnero, rpc_cfg, network)
}

/// As [`node_status`], for a coin of the Zcash family: the node's next-block branch id is
/// compared with the coin's own branch selection.
pub fn node_status_for(
    coin: crate::params::ZcashCoin,
    rpc_cfg: &RpcConfig,
    network: Network,
) -> NodeStatus {
    let mut s = NodeStatus {
        mode: rpc_cfg.mode,
        ..Default::default()
    };
    let rpc = match Rpc::new(rpc_cfg.clone()) {
        Ok(r) => r,
        Err(e) => {
            s.error = Some(e.to_string());
            return s;
        }
    };
    match sync::probe_for(coin, &rpc, network, true) {
        Ok(p) => {
            s.reachable = true;
            s.network_matches = true;
            s.chain = Some(p.chain);
            s.blocks = Some(p.view.tip);
            s.best_block_hash = p.view.best_block_hash;
            s.verification_progress = p.view.verification_progress;
            s.peers = p.view.peers;
            s.health = p.view.health;
        }
        Err(WalletError::NodeNetworkMismatch { node, .. }) => {
            s.reachable = true;
            s.chain = Some(node);
        }
        Err(e) => {
            s.rate_limited = matches!(e, WalletError::NodeBusy(_));
            s.reachable = !matches!(
                e,
                WalletError::NodeUnreachable(_)
                    | WalletError::NodeBusy(_)
                    | WalletError::CookieUnreadable(_)
            );
            s.error = Some(e.to_string());
        }
    }
    s.synced = is_synced_mode(
        s.mode,
        s.reachable,
        s.network_matches,
        s.blocks,
        network,
        s.peers,
        s.health.as_ref(),
    );
    s
}

/// Whether a shielded plan spends, pays or keeps anything in Orchard.
fn plan_uses_orchard(plan: &crate::shield::ShieldedPlan) -> bool {
    let s = plan.shape();
    s.orchard_spends > 0 || s.orchard_outputs > 0
}

/// Whether a shielded plan spends or creates a Sapling note.
fn plan_uses_sapling(plan: &crate::shield::ShieldedPlan) -> bool {
    let s = plan.shape();
    s.sapling_spends > 0 || s.sapling_outputs > 0
}

/// Whether a shielded plan pays a transparent recipient.
fn plan_has_t_out(plan: &crate::shield::ShieldedPlan) -> bool {
    plan.payments()
        .iter()
        .any(|p| matches!(p.recipient, crate::shield::Recipient::Transparent(_)))
}

/// The coin's constants are known and the coin is live on this network.
fn check_coin_live(coin: crate::params::ZcashCoin, network: Network) -> Result<()> {
    crate::params::check_coin_constants(coin)?;
    crate::params::ZcashParams::new(coin, network).ensure_supported()?;
    crate::params::ZcashParams::new(coin, network).ensure_coin_live()?;
    Ok(())
}

/// Refuses to create a wallet over an existing file.
fn ensure_absent(path: &Path) -> Result<()> {
    if path.exists() {
        return Err(WalletError::FileExists(path.to_path_buf()));
    }
    Ok(())
}

mod subtle_eq {
    pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
        if a.len() != b.len() {
            return false;
        }
        a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn synced_ignores_the_time_estimate() {
        use super::is_synced;
        use crate::Network::*;
        // The user's case: Testnet at its tip with peers, estimate 0.985. Synced.
        assert!(is_synced(true, true, Some(1051), Testnet, Some(3)));
        // No peers on Testnet: not usable.
        assert!(!is_synced(true, true, Some(1051), Testnet, Some(0)));
        assert!(!is_synced(true, true, Some(1051), Testnet, None));
        // Regtest has no peers by design.
        assert!(is_synced(true, true, Some(5), Regtest, Some(0)));
        assert!(!is_synced(false, true, Some(5), Regtest, None));
        assert!(!is_synced(true, false, Some(5), Testnet, Some(3)));
        assert!(!is_synced(true, true, None, Testnet, Some(3)));
    }

    #[test]
    fn create_open_import_addresses() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.wallet");
        let rpc = RpcConfig::default_for(Network::Regtest);
        let (mut w, seed, _b) = Wallet::create_for_with_birthday(
            crate::params::ZcashCoin::Zecnero,
            &p,
            "pw",
            Network::Regtest,
            RpcConfig::default_for(Network::Regtest),
            Some(1),
        )
        .unwrap();
        assert_eq!(seed.words().len(), 24);
        assert!(w.verify_seed(seed.phrase()));
        assert!(!w.verify_seed("abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about"));
        let a0 = w.addresses()[0].address.clone();
        let a1 = w.new_receive_address().unwrap();
        assert_eq!(a1.path.as_deref(), Some("m/44'/1'/0'/0/1"));
        let imp = w
            .import_wif(
                "cMahea7zqjxrtgAbB7LSGbcQUr1uX1ojuat9jZodMN87JcbXMTcA",
                Some("t".into()),
            )
            .unwrap();
        assert_eq!(imp.address, "nmH2sBPxwa1KyUGqPf37WMsk9ZQrWM7uZ67");
        // Locked while open, in this process and (see tests/lock.rs) in another one.
        assert!(matches!(
            Wallet::open(&p, "pw"),
            Err(WalletError::WalletInUse(_))
        ));
        drop(w);
        assert!(matches!(
            Wallet::open(&p, "bad"),
            Err(WalletError::WrongPassphrase)
        ));
        let w = Wallet::open(&p, "pw").unwrap();
        let addrs: Vec<String> = w.addresses().into_iter().map(|a| a.address).collect();
        assert_eq!(addrs, vec![a0.clone(), a1.address, imp.address]);
        assert!(matches!(
            Wallet::create(&p, "pw", Network::Regtest, RpcConfig::default_for(Network::Regtest)),
            Err(WalletError::FileExists(_))
        ));
        // Restoring the same seed elsewhere yields the same first address (node down: sync fails silently).
        let mut rpc2 = rpc;
        rpc2.url = "http://127.0.0.1:1".into();
        let w2 = Wallet::restore(
            &dir.path().join("r.wallet"),
            "x",
            seed.phrase(),
            Network::Regtest,
            rpc2,
        )
        .unwrap();
        assert_eq!(w2.addresses()[0].address, a0);
        let raw = std::fs::read_to_string(&p).unwrap();
        assert!(!raw.contains(seed.words()[0].as_str()) || seed.words()[0].len() < 4);
    }

    #[test]
    fn a_passphrase_change_that_was_not_saved_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("c.wallet");
        // The wallet was created with the passphrase "old": the failing change is
        // from "old" to "new", and the file must still open with "old" after it.
        let mut w = wallet_at_one_with(&p, Network::Regtest, "old");
        // The next file write on this thread fails before touching disk.
        crate::storage::FAIL_NEXT_WRITE.with(|f| f.set(true));
        assert!(w.change_passphrase("old", "new").is_err());
        // The next save of the same session (a GUI keeps the wallet open) keeps the file under
        // the passphrase the user was told is still in place.
        w.new_receive_address().unwrap();
        crate::storage::read_encrypted(&p, "old").unwrap();
        assert!(matches!(
            crate::storage::read_encrypted(&p, "new"),
            Err(WalletError::WrongPassphrase)
        ));
        assert!(matches!(
            w.reveal_seed("new"),
            Err(WalletError::WrongPassphrase)
        ));
        drop(w);
        let mut w = Wallet::open(&p, "old").unwrap();
        w.change_passphrase("old", "new").unwrap();
        drop(w);
        Wallet::open(&p, "new").unwrap();
    }

    #[test]
    fn coinbase_is_shield_only_by_default_on_every_network() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("wallet.bin");
        for net in [Network::Testnet, Network::Regtest] {
            let p = dir.path().join(format!("{net}.wallet"));
            let mut w = wallet_at_one(&p, net);
            assert!(
                !w.transparent_coinbase_spendable(),
                "{net}: default is the Mainnet rule"
            );
            w.set_allow_unshielded_coinbase(true).unwrap();
            assert!(w.transparent_coinbase_spendable());
            drop(w);
            // Never persisted: reopening starts from the Mainnet rule again.
            let w = Wallet::open(&p, "pw").unwrap();
            assert!(
                !w.transparent_coinbase_spendable(),
                "{net}: opt-in must not persist"
            );
        }
    }

    #[test]
    fn sapling_address_is_the_latest_generated_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("z.wallet");
        let mut rpc = RpcConfig::default_for(Network::Testnet);
        rpc.url = "http://127.0.0.1:1".into();
        let mut w = wallet_at_one(&p, Network::Testnet);
        let d = w.sapling_address().unwrap().address;
        assert_eq!(
            w.sapling_address().unwrap().address,
            d,
            "stable before any new one"
        );
        let mut seen = vec![d.clone()];
        for _ in 0..3 {
            let n = w.new_sapling_address().unwrap();
            assert!(!seen.contains(&n.address), "new address must be new");
            assert_eq!(
                w.sapling_address().unwrap().address,
                n.address,
                "current = latest"
            );
            seen.push(n.address);
        }
        let last = seen.last().unwrap().clone();
        drop(w);
        let w = Wallet::open(&p, "pw").unwrap();
        assert_eq!(
            w.sapling_address().unwrap().address,
            last,
            "persisted across reopen"
        );
    }

    #[test]
    fn mainnet_wallet_uses_8733_and_refuses_unshielded_coinbase() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("wallet.bin");
        let mut rpc = RpcConfig::default_for(Network::Mainnet);
        assert_eq!(rpc.url, "http://127.0.0.1:8732");
        rpc.url = "http://127.0.0.1:1".into();
        let mut w = wallet_at_one(&p, Network::Mainnet);
        let a = &w.addresses()[0];
        assert!(a.address.starts_with("N1"), "{}", a.address);
        assert_eq!(a.path.as_deref(), Some("m/44'/8733'/0'/0/0"));
        assert!(matches!(
            w.sapling_address(),
            Err(WalletError::OrchardOnly(_))
        ));
        assert!(w.unified_address().unwrap().address.starts_with("nu1"));
        assert!(w.set_allow_unshielded_coinbase(true).is_err());
        assert!(!w.transparent_coinbase_spendable());
        assert_eq!("mainnet".parse::<Network>().unwrap(), Network::Mainnet);
    }

    fn offline(net: Network) -> RpcConfig {
        let mut rpc = RpcConfig::default_for(net);
        rpc.url = "http://127.0.0.1:1".into();
        rpc
    }

    /// A test wallet with an explicit birthday of 1. Wallet::create with no birthday
    /// asks the node for the tip (a new wallet scans from the current block); these tests
    /// have no node, and their synthetic chains start at height 1, so 1 is from the start.
    fn wallet_at_one(path: &std::path::Path, net: Network) -> Wallet {
        Wallet::create_for_with_birthday(
            crate::params::ZcashCoin::Zecnero,
            path,
            "pw",
            net,
            offline(net),
            Some(1),
        )
        .unwrap()
        .0
    }

    /// A test wallet with an explicit birthday of 1 and the given passphrase
    /// (a few tests change the passphrase from what it was created with).
    fn wallet_at_one_with(path: &std::path::Path, net: Network, passphrase: &str) -> Wallet {
        Wallet::create_for_with_birthday(
            crate::params::ZcashCoin::Zecnero,
            path,
            passphrase,
            net,
            offline(net),
            Some(1),
        )
        .unwrap()
        .0
    }

    /// A wallet file whose Argon2id settings are below the current defaults is re-sealed on
    /// open, so the header records the current settings afterwards. Test defaults are the
    /// lowered `cfg(test)` values, so the file is rewritten below them first.
    #[test]
    fn weak_kdf_file_is_resealed_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("k.wallet");
        let w = wallet_at_one_with(&p, Network::Regtest, "pw");
        drop(w);
        // Rewrite the header with a memory cost that is below the defaults but still at the
        // storage floor; the AEAD header check would reject an edit, so re-seal with that KDF.
        let (_, net, _, pt) = crate::storage::read_encrypted_full(&p, "pw").unwrap();
        crate::storage::write_encrypted_with_kdf_for_test(&p, net, "pw", &pt, 8 * 1024, 1, 1)
            .unwrap();
        let before = crate::storage::file_kdf(&p).unwrap();
        assert!(crate::storage::kdf_below_current(&before) || before.m_cost_kib == 8 * 1024);
        let w = Wallet::open(&p, "pw").unwrap();
        drop(w);
        let after = crate::storage::file_kdf(&p).unwrap();
        assert_eq!(after.m_cost_kib, 8 * 1024);
        assert!(!crate::storage::kdf_below_current(&after));
        Wallet::open(&p, "pw").unwrap();
    }

    #[test]
    fn shielded_only_refuses_transparent_recipients() {
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let refused = |r: Result<SendPreview>| matches!(r, Err(WalletError::ShieldedOnly(_)));
        let a = crate::params::TESTNET_SHIELDED_ONLY_HEIGHT.unwrap();
        for (net, t, tip) in [
            (Network::Mainnet, "N1Bm72r9hZ9WvgLEDJiM3gPKNH4Ku4n3BGR", 0),
            (
                Network::Testnet,
                "nmH2sBPxwa1KyUGqPf37WMsk9ZQrWM7uZ67",
                a - 1,
            ),
        ] {
            let p_net = dir.path().join(format!("{net}.wallet"));
            let mut w = wallet_at_one(&p_net, net);
            w.data.transparent.height = tip;
            assert!(w.shielded_only(), "{net}");
            assert!(refused(w.preview_send(t, 100_000_000)), "{net}");
            assert!(refused(w.preview_send_memo(t, 100_000_000, None)), "{net}");
            assert!(
                refused(w.preview_send_shielded(t, 100_000_000, None)),
                "{net}"
            );
            assert!(refused(w.preview_sweep(t)), "{net}");
            let own = w.addresses()[0].address.clone();
            assert!(refused(w.preview_sweep_from(&own, t)), "{net}");
            assert!(
                refused(w.preview_send_many_shielded(&[Payment {
                    to: t.into(),
                    amount: 100_000_000,
                    memo: None
                }])),
                "{net}"
            );
            let e = w.preview_send(t, 100_000_000).unwrap_err().to_string();
            assert!(e.contains("unified") && e.contains("shield"), "{e}");
            assert_eq!(e.contains("Sapling"), net == Network::Testnet, "{e}");
            // Turning the session switch off cannot relax the network's rule.
            w.set_shielded_only(false).unwrap();
            assert!(w.shielded_only(), "{net}");
        }
        // Testnet before activation (next block below the height): transparent payments are
        // still built; the node being down is what stops this offline one.
        let p = dir.path().join("t2.wallet");
        let mut w = wallet_at_one(&p, Network::Testnet);
        w.data.transparent.height = a - 2;
        assert!(!w.shielded_only());
        assert!(!refused(w.preview_send(
            "nmH2sBPxwa1KyUGqPf37WMsk9ZQrWM7uZ67",
            100_000_000
        )));
        // Regtest: off by default (the node's knob decides), on when asked.
        let p2 = dir.path().join("r.wallet");
        let mut r = wallet_at_one(&p2, Network::Regtest);
        assert!(!r.shielded_only());
        let t = "nmFjRjhupgdgVhG9GW8USBQyWhoJ84tLMND";
        assert!(!refused(r.preview_send(t, 100_000_000)));
        r.set_shielded_only(true).unwrap();
        assert!(refused(r.preview_send(t, 100_000_000)));
        r.set_shielded_only(false).unwrap();
        assert!(!r.shielded_only());
    }

    fn sapling_address_of(net: Network) -> String {
        let s = crate::sapling::SaplingKeys::from_seed(crate::params::ZcashCoin::Zecnero, net, &[5u8; 64]);
        crate::sapling::encode_address(crate::params::ZcashCoin::Zecnero, net, &s.address_from(0).unwrap().1)
    }

    /// A unified address with only a Sapling receiver.
    fn sapling_only_unified(net: Network) -> String {
        use zcash_address::unified::{self, Encoding};
        use zcash_protocol::consensus::{NetworkConstants, Parameters};
        let s = crate::sapling::SaplingKeys::from_seed(crate::params::ZcashCoin::Zecnero, net, &[5u8; 64]);
        let items = vec![unified::Receiver::Sapling(
            s.address_from(0).unwrap().1.to_bytes(),
        )];
        unified::Address::try_from_items(
            unified::Revision::R0,
            items
                .iter()
                .map(|r| unified::Uitem::Data(r.clone()))
                .collect(),
        )
        .unwrap()
        // The library's encode stamps Zcash's HRPs; the wallet's own HRP is
        // what a real recipient string would carry.
        .encode_with_hrp(net.params().hrp_unified_address())
    }

    fn receivers(w: &Wallet, ua: &str) -> (bool, bool, bool) {
        let r = crate::orchard_pool::decode_unified(w.data.coin, w.network(), ua)
            .unwrap()
            .unwrap();
        (
            r.orchard.is_some(),
            r.sapling.is_some(),
            r.p2pkh.is_some() || r.p2sh.is_some(),
        )
    }

    #[test]
    fn mainnet_is_orchard_only() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("wallet.bin");
        let net = Network::Mainnet;
        let mut w = wallet_at_one(&p, net);
        assert!(!w.sapling_allowed());
        let orchard_only = |r: &Result<SendPreview>| matches!(r, Err(WalletError::OrchardOnly(_)));

        // Addresses: the unified address has the Orchard receiver only; no Sapling address.
        let ua = w.unified_address().unwrap();
        assert!(ua.address.starts_with("nu1"), "{}", ua.address);
        assert_eq!(receivers(&w, &ua.address), (true, false, false));
        assert_eq!(ua.path.as_deref(), Some("m_Orchard/32'/8733'/0' d0"));
        assert!(matches!(
            w.sapling_address(),
            Err(WalletError::OrchardOnly(_))
        ));
        assert!(matches!(
            w.new_sapling_address(),
            Err(WalletError::OrchardOnly(_))
        ));
        assert_eq!(w.current_addresses().unwrap().1.address, ua.address);
        // Every Orchard index can be handed out: no Sapling diversifier to skip to.
        let next = w.new_unified_address().unwrap();
        assert_eq!(
            (next.index, receivers(&w, &next.address)),
            (Some(1), (true, false, false))
        );
        assert_eq!(w.new_unified_address().unwrap().index, Some(2));

        // Recipients: a Sapling address and a unified address without Orchard are refused.
        let z = sapling_address_of(net);
        assert!(z.starts_with("ns1"), "{z}");
        let zu = sapling_only_unified(net);
        for to in [&z, &zu] {
            assert!(orchard_only(&w.preview_send(to, 100_000_000)), "{to}");
            assert!(
                orchard_only(&w.preview_send_shielded(to, 100_000_000, None)),
                "{to}"
            );
            assert!(orchard_only(&w.preview_sweep(to)), "{to}");
            assert!(
                orchard_only(&w.preview_send_many_shielded(&[Payment {
                    to: to.clone(),
                    amount: 100_000_000,
                    memo: None
                }])),
                "{to}"
            );
        }
        let e = w.preview_send(&z, 100_000_000).unwrap_err().to_string();
        assert!(e.contains("Orchard only") && e.contains("nu1"), "{e}");
        // Shields go to Orchard: a Sapling shield is refused before any node is asked.
        assert!(orchard_only(
            &w.preview_shield_to(crate::shield::Pool::Sapling)
        ));

        // Viewing keys: the Orchard item only, no Sapling forms.
        let e = w.export_viewing_keys("pw").unwrap();
        assert!(e.sapling_extfvk.is_none() && e.sapling_uivk.is_none() && e.sapling_ivk.is_none());
        let k = crate::viewkey::decode(crate::params::ZcashCoin::Zecnero, net, e.ufvk.as_deref().unwrap()).unwrap();
        assert!(k.keys.sapling.is_none() && k.keys.orchard.is_some());
        let k = crate::viewkey::decode(crate::params::ZcashCoin::Zecnero, net, &e.uivk).unwrap();
        assert!(k.keys.sapling.is_none() && k.keys.orchard.is_some());

        // Exchange: unified deposit addresses only; Sapling withdrawals refused.
        assert!(matches!(
            w.new_deposit_address(crate::exchange::DepositAddressKind::Sapling, None),
            Err(WalletError::OrchardOnly(_))
        ));
        let d = w
            .new_deposit_address(crate::exchange::DepositAddressKind::Unified, None)
            .unwrap();
        assert_eq!(receivers(&w, &d.address), (true, false, false));
        for to in [&z, &zu] {
            let c = w.validate_address(to);
            assert!(c.valid && !c.can_withdraw_to, "{to}: {c:?}");
        }
        let c = w.validate_address(&d.address);
        assert!(
            c.can_withdraw_to && c.pays_pool.as_deref() == Some("orchard"),
            "{c:?}"
        );
        // The Regtest switch is not for Mainnet.
        assert!(w.set_orchard_only(true).is_err());
    }

    #[test]
    fn testnet_keeps_sapling_and_regtest_switches_to_orchard_only() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("wallet.bin");
        // Testnet: Sapling stays; the unified address has Orchard and Sapling, no transparent.
        let net = Network::Testnet;
        let mut t = wallet_at_one(&p, net);
        assert!(t.sapling_allowed());
        assert_eq!(
            receivers(&t, &t.unified_address().unwrap().address),
            (true, true, false)
        );
        assert!(t
            .sapling_address()
            .unwrap()
            .address
            .starts_with("ntestsapling1"));
        assert!(t.validate_address(&sapling_address_of(net)).can_withdraw_to);
        assert!(
            t.set_orchard_only(true).is_err(),
            "the switch is Regtest only"
        );
        assert!(t
            .export_viewing_keys("pw")
            .unwrap()
            .sapling_extfvk
            .is_some());

        // Regtest: as the Testnet until the switch is on, then as Mainnet.
        let net = Network::Regtest;
        let p2 = dir.path().join("r.wallet");
        let mut r = wallet_at_one(&p2, net);
        let z = sapling_address_of(net);
        assert!(r.sapling_allowed());
        assert_eq!(
            receivers(&r, &r.unified_address().unwrap().address),
            (true, true, false)
        );
        r.set_orchard_only(true).unwrap();
        assert!(!r.sapling_allowed());
        assert_eq!(
            receivers(&r, &r.unified_address().unwrap().address),
            (true, false, false)
        );
        assert!(matches!(
            r.sapling_address(),
            Err(WalletError::OrchardOnly(_))
        ));
        assert!(matches!(
            r.preview_send(&z, 100_000_000),
            Err(WalletError::OrchardOnly(_))
        ));
        assert!(matches!(
            r.preview_shield_to(crate::shield::Pool::Sapling),
            Err(WalletError::OrchardOnly(_))
        ));
        assert!(!r.validate_address(&z).can_withdraw_to);
        r.set_orchard_only(false).unwrap();
        assert!(r.sapling_allowed() && r.sapling_address().is_ok());
    }

    /// A Sapling note record for unit tests that never build a transaction.
    fn sapling_note(i: u8, value: u64, height: u32) -> crate::sapling::NoteRec {
        crate::sapling::NoteRec {
            txid: format!("{i:02x}").repeat(32),
            output_index: 0,
            height,
            value,
            internal: false,
            recipient: String::new(),
            rseed: String::new(),
            nullifier: hex::encode([i; 32]),
            memo: String::new(),
            witness: String::new(),
            spent_in: None,
            spent_height: None,
        }
    }

    /// Scan state at `height` holding `notes`.
    fn scanned_with(w: &mut Wallet, height: u32, notes: Vec<crate::sapling::NoteRec>) {
        w.data.transparent.height = height;
        w.data.sapling.as_mut().unwrap().tip = Some(crate::sapling::ScanPoint {
            height,
            block_hash: String::new(),
            tree: String::new(),
            notes,
            orchard_tree: String::new(),
            orchard_notes: vec![],
            ironwood_tree: String::new(),
            ironwood_notes: vec![],
            pq_coins: None,
            pq_history: false,
        });
    }

    /// History shows a memo without control characters: its sender chooses every byte.
    #[test]
    fn history_memos_have_no_control_characters() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("wallet.bin");
        let net = Network::Regtest;
        let mut w = wallet_at_one(&p, net);
        let mut note = sapling_note(1, 100_000, 10);
        let memo: zcash_protocol::memo::Memo =
            "paid\r\n\u{1b}[2JReceived 500 ZMR\u{9b}0m".parse().unwrap();
        note.memo = hex::encode(zcash_protocol::memo::MemoBytes::from(memo).as_array());
        let tx = crate::sapling::TxInfo {
            txid: note.txid.clone(),
            height: Some(10),
            time: None,
            coinbase: false,
            inputs: vec![],
            outputs: vec![],
            sapling_spends: 0,
            sapling_value_balance: -100_000,
            sent_to: vec![],
            orchard_actions: 0,
            orchard_value_balance: 0,
            ironwood_value_balance: 0,
            compact: false,
            pq: None,
        };
        w.data
            .sapling
            .as_mut()
            .unwrap()
            .txs
            .insert(tx.txid.clone(), tx);
        scanned_with(&mut w, 20, vec![note]);
        let h = w.local_history(10);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].memos, vec!["paid  [2JReceived 500 ZMR0m".to_string()]);
    }

    /// The Testnet is Orchard only from NU2 (API v4.4). With the next block at NU2: Sapling
    /// recipients (a Sapling address, a unified address without Orchard), Sapling shields,
    /// Sapling and Sapling-only deposit addresses are refused, saying from which block; the
    /// unified address loses its Sapling receiver; Sapling notes are frozen, not spendable.
    /// One block earlier all of it is still allowed. Fails if Sapling is allowed from NU2.
    #[test]
    fn testnet_is_orchard_only_from_nu2() {
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("wallet.bin");
        let net = Network::Testnet;
        let nu2 = crate::params::TESTNET_NU2_HEIGHT;
        let mut w = wallet_at_one(&p, net);
        let z = sapling_address_of(net);
        let zu = sapling_only_unified(net);
        let orchard_only = |r: &Result<SendPreview>| matches!(r, Err(WalletError::OrchardOnly(_)));

        // Next block NU2 - 1: Sapling as before, and NU2 is ahead.
        scanned_with(&mut w, nu2 - 2, vec![sapling_note(1, 300_000_000, 10)]);
        assert!(w.sapling_allowed());
        assert_eq!(w.orchard_only_ahead(), Some(nu2));
        assert_eq!(
            receivers(&w, &w.unified_address().unwrap().address),
            (true, true, false)
        );
        assert!(w.sapling_address().is_ok());
        for to in [&z, &zu] {
            assert!(
                !orchard_only(&w.preview_send_shielded(to, 100_000_000, None)),
                "{to}"
            );
        }
        let b = w.local_balance();
        assert_eq!(
            (b.shielded_spendable, b.sapling_frozen, b.total),
            (300_000_000, 0, 300_000_000)
        );

        // Next block NU2: Orchard only.
        scanned_with(&mut w, nu2 - 1, vec![sapling_note(1, 300_000_000, 10)]);
        assert!(!w.sapling_allowed());
        assert_eq!(w.orchard_only_ahead(), None);
        for to in [&z, &zu] {
            assert!(orchard_only(&w.preview_send(to, 100_000_000)), "{to}");
            assert!(
                orchard_only(&w.preview_send_shielded(to, 100_000_000, None)),
                "{to}"
            );
            assert!(orchard_only(&w.preview_sweep(to)), "{to}");
            assert!(
                orchard_only(&w.preview_send_many_shielded(&[Payment {
                    to: to.clone(),
                    amount: 100_000_000,
                    memo: None
                }])),
                "{to}"
            );
            assert!(!w.validate_address(to).can_withdraw_to, "{to}");
        }
        let e = w
            .preview_send_shielded(&z, 100_000_000, None)
            .unwrap_err()
            .to_string();
        assert!(
            e.contains(&format!("Orchard only from block {nu2} (NU2)")) && e.contains("nutest1"),
            "{e}"
        );
        assert!(orchard_only(
            &w.preview_shield_to(crate::shield::Pool::Sapling)
        ));
        assert!(matches!(
            w.move_plan(w.spendable_notes()),
            Err(WalletError::OrchardOnly(_))
        ));
        assert!(matches!(
            w.sapling_address(),
            Err(WalletError::OrchardOnly(_))
        ));
        assert!(matches!(
            w.new_sapling_address(),
            Err(WalletError::OrchardOnly(_))
        ));
        assert_eq!(
            receivers(&w, &w.unified_address().unwrap().address),
            (true, false, false)
        );
        assert!(matches!(
            w.new_deposit_address(crate::exchange::DepositAddressKind::Sapling, None),
            Err(WalletError::OrchardOnly(_))
        ));
        // The Sapling note is frozen: neither spendable nor counted.
        let b = w.local_balance();
        assert_eq!(
            (b.shielded_spendable, b.sapling_frozen, b.total),
            (0, 300_000_000, 0)
        );
        assert!(w.sapling_notes_now().is_empty());
        // The Sapling viewing keys stay, for the history before NU2.
        assert!(w
            .export_viewing_keys("pw")
            .unwrap()
            .sapling_extfvk
            .is_some());
    }

    /// Change and the move to Orchard before Regtest NU2 (NU1 at 2, NU2 at 160). Change goes
    /// to Orchard once an Orchard-only height is known, so no new Sapling note is made that
    /// NU2 would freeze; `move_plan` takes every Sapling note into one Orchard output with no
    /// Sapling output of value, and its preview expires below NU2. From NU2 nothing moves.
    #[test]
    fn move_to_orchard_before_nu2() {
        use crate::shield::{PlannedPayment, Pool, Recipient};
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("wallet.bin");
        let net = Network::Regtest;
        let mut w = wallet_at_one(&p, net);
        crate::params::set_regtest_nu1_height(Some(2));
        crate::params::set_regtest_nu2_height(None);
        let notes: Vec<_> = (1..=5u8)
            .map(|i| sapling_note(i, u64::from(i) * 10_000_000, 10))
            .collect();
        scanned_with(&mut w, 120, notes.clone());
        let ua = w.unified_address().unwrap().address;
        let z = sapling_address_of(net);
        let pay = |to: Recipient| {
            vec![PlannedPayment {
                recipient: to,
                amount: 5_000_000,
            }]
        };
        let to_z = Recipient::Sapling {
            address: z.clone(),
            memo_hex: String::new(),
        };
        let to_o = Recipient::Orchard {
            address: ua.clone(),
            memo_hex: String::new(),
        };

        // No NU2 on the node: a Sapling-to-Sapling payment keeps Sapling change.
        let plan = w
            .select_shielded_payments(&[], &notes, &[], &[], pay(to_z.clone()))
            .unwrap();
        assert_eq!(plan.own_pool, Pool::Sapling);
        // NU2 at 160: change goes to Orchard, even paying Sapling from Sapling.
        crate::params::set_regtest_nu2_height(Some(160));
        assert_eq!(w.orchard_only_ahead(), Some(160));
        for to in [to_z, to_o] {
            let plan = w
                .select_shielded_payments(&[], &notes, &[], &[], pay(to.clone()))
                .unwrap();
            assert!(plan.change > 0);
            assert_eq!(plan.own_pool, Pool::Orchard, "{to:?}");
        }

        // The move: every note, one Orchard output, the ZIP-317 fee of 5 Sapling spends and 2
        // Orchard actions (25,000 + 10,000), nothing to Sapling.
        let plan = w.move_plan(notes.clone()).unwrap();
        let total: u64 = notes.iter().map(|n| n.value).sum();
        assert_eq!(plan.notes.len(), notes.len());
        assert!(notes
            .iter()
            .all(|n| plan.notes.iter().any(|k| k.nullifier == n.nullifier)));
        let shape = plan.shape();
        assert_eq!(
            (
                shape.sapling_spends,
                shape.sapling_outputs,
                shape.orchard_outputs,
                shape.t_outputs
            ),
            (5, 0, 1, 0)
        );
        assert_eq!(
            (plan.own_pool, plan.recipient.clone(), plan.change),
            (Pool::Orchard, None, 0)
        );
        assert_eq!((plan.fee, plan.amount), (35_000, total - 35_000));
        let own = w.own_address(Pool::Orchard);
        let p = w.make_shielded_preview(&own, plan, "move", true).unwrap();
        assert_eq!(
            (
                p.kind.as_str(),
                p.own_pool.as_str(),
                p.notes,
                p.orchard_notes
            ),
            ("move", "orchard", 5, 0)
        );
        assert_eq!(
            p.expiry_height, 159,
            "a move built for block 121 expires below NU2"
        );
        // Close to NU2 the expiry is capped below it.
        scanned_with(&mut w, 150, notes.clone());
        let plan = w.move_plan(notes.clone()).unwrap();
        assert_eq!(
            w.make_shielded_preview(&own, plan, "move", true)
                .unwrap()
                .expiry_height,
            159
        );
        // More notes than one transaction takes: the largest MAX_INPUTS.
        let many: Vec<_> = (1..=(tx::MAX_INPUTS as u32 + 3))
            .map(|i| {
                let mut n = sapling_note(0, 100_000 + u64::from(i), 10);
                n.nullifier = format!("{i:064x}");
                n
            })
            .collect();
        let plan = w.move_plan(many.clone()).unwrap();
        assert_eq!(plan.notes.len(), tx::MAX_INPUTS);
        assert!(plan.notes.iter().all(|k| k.value > 100_003));
        // After a node refused a move as too large (HTTP 413): half as many notes, down to one.
        assert_eq!(w.input_cap(), tx::MAX_INPUTS);
        assert_eq!(w.halve_input_cap(), Some(75));
        let plan = w.move_plan(many.clone()).unwrap();
        assert_eq!(plan.notes.len(), 75);
        assert!(plan.notes.iter().all(|k| k.value > 100_003 + 75));
        let caps: Vec<_> = std::iter::from_fn(|| w.halve_input_cap()).collect();
        assert_eq!(caps, [37, 18, 9, 4, 2, 1]);
        assert_eq!(w.move_plan(many).unwrap().notes.len(), 1);
        // Nothing to move, or worth less than the fee.
        assert!(matches!(
            w.move_plan(vec![]),
            Err(WalletError::InsufficientFunds { spendable: 0, .. })
        ));
        assert!(matches!(
            w.move_plan(vec![sapling_note(9, 9_000, 10)]),
            Err(WalletError::InsufficientFunds {
                spendable: 9_000,
                ..
            })
        ));
        // From NU2 (next block 160) Sapling notes can no longer be spent.
        scanned_with(&mut w, 159, notes.clone());
        assert!(matches!(
            w.move_plan(notes),
            Err(WalletError::OrchardOnly(_))
        ));
        // Before NU1 there is no Orchard to move to.
        crate::params::set_regtest_nu2_height(None);
        crate::params::set_regtest_nu1_height(Some(500));
        assert!(matches!(
            w.move_plan(vec![sapling_note(1, 300_000_000, 10)]),
            Err(WalletError::Refused(_))
        ));
        crate::params::set_regtest_nu1_height(None);
    }

    /// Regtest wallet at tip 120 with NU1 at 2 and NU2 at 160: change goes to Orchard.
    fn wallet_before_nu2(dir: &std::path::Path) -> Wallet {
        let net = Network::Regtest;
        let p = dir.join("d.wallet");
        let mut w = wallet_at_one(&p, net);
        crate::params::set_regtest_nu1_height(Some(2));
        crate::params::set_regtest_nu2_height(Some(160));
        scanned_with(&mut w, 120, vec![]);
        w
    }

    fn zip317(p: &crate::shield::ShieldedPlan) -> u64 {
        crate::shield::zip317_fee(crate::params::ZcashCoin::Zecnero, Network::Regtest, 121, &p.shape()).unwrap()
    }

    /// A remainder below the dust limit is never added to the fee: a shielded send keeps it as
    /// a change note, however small (notes have no dust rule), to Orchard with NU2 ahead, and
    /// the fee is exactly ZIP-317. Fails if the remainder is paid as fee.
    #[test]
    fn small_shielded_change_is_a_note_not_fee() {
        use crate::shield::{PlannedPayment, Pool, Recipient};
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let w = wallet_before_nu2(dir.path());
        let to = Recipient::Orchard {
            address: w.unified_address().unwrap().address,
            memo_hex: String::new(),
        };
        let pay = |amount| {
            vec![PlannedPayment {
                recipient: to.clone(),
                amount,
            }]
        };
        let big = sapling_note(1, 10_000_000, 10);
        let notes = std::slice::from_ref(&big);
        let fee = w
            .select_shielded_payments(&[], notes, &[], &[], pay(5_000_000))
            .unwrap()
            .fee;
        let plan = w
            .select_shielded_payments(&[], notes, &[], &[], pay(big.value - fee - 20))
            .unwrap();
        assert_eq!(
            (plan.notes.len(), plan.change, plan.fee),
            (1, 20, zip317(&plan))
        );
        assert_eq!(plan.own_pool, Pool::Orchard);
        crate::params::set_regtest_nu1_height(None);
        crate::params::set_regtest_nu2_height(None);
    }

    /// A remainder that is more than the fee without change but does not pay for the change
    /// output (here a third Orchard action, 5,000 zats) is neither change nor fee: another note
    /// is spent, and with none left the send is refused, saying what to pay instead.
    #[test]
    fn remainder_short_of_the_change_fee_spends_another_note_or_is_refused() {
        use crate::shield::{PlannedPayment, Recipient};
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let mut w = wallet_before_nu2(dir.path());
        let a = w.unified_address().unwrap().address;
        let b = w.new_unified_address().unwrap().address;
        let pay = |first| {
            [(a.clone(), first), (b.clone(), 1_000_000)]
                .into_iter()
                .map(|(address, amount)| PlannedPayment {
                    recipient: Recipient::Orchard {
                        address,
                        memo_hex: String::new(),
                    },
                    amount,
                })
                .collect::<Vec<_>>()
        };
        let big = sapling_note(1, 10_000_000, 10);
        let small = sapling_note(2, 1_000_000, 10);
        let one = std::slice::from_ref(&big);
        let mut p = w
            .select_shielded_payments(&[], one, &[], &[], pay(5_000_000))
            .unwrap();
        let fee_change = p.fee;
        p.change = 0;
        let fee_nochange = zip317(&p);
        assert!(fee_change > fee_nochange + 1_000);
        // 1,000 zats over the fee without change.
        let first = big.value - 1_000_000 - fee_nochange - 1_000;
        let plan = w
            .select_shielded_payments(&[], &[big.clone(), small.clone()], &[], &[], pay(first))
            .unwrap();
        assert_eq!(plan.notes.len(), 2);
        assert_eq!(plan.fee, zip317(&plan));
        assert_eq!(
            plan.change,
            big.value + small.value - first - 1_000_000 - plan.fee
        );
        let e = w
            .select_shielded_payments(&[], one, &[], &[], pay(first))
            .unwrap_err();
        assert!(
            matches!(&e, WalletError::Refused(m) if m.contains("pay 1000 zats more")),
            "{e}"
        );
        // Paying the 1,000 zats as well: no change, and the fee is still ZIP-317.
        let plan = w
            .select_shielded_payments(&[], one, &[], &[], pay(first + 1_000))
            .unwrap();
        assert_eq!((plan.change, plan.fee), (0, zip317(&plan)));
        crate::params::set_regtest_nu1_height(None);
        crate::params::set_regtest_nu2_height(None);
    }

    #[test]
    fn immature_coinbase_says_when_it_can_be_shielded() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("wallet.bin");
        let net = Network::Regtest;
        let mut w = wallet_at_one(&p, net);
        assert_eq!(w.immature_coinbase(), None);
        let address = w.addresses()[0].address.clone();
        let utxo = |height: u32, satoshis: u64, coinbase: bool| StoredUtxo {
            node: NodeUtxo {
                address: address.clone(),
                txid: format!("{height:064x}"),
                output_index: 0,
                script: String::new(),
                satoshis,
                height,
            },
            coinbase,
        };
        // Tip 200: coinbase from 101 on is immature (the next block is 201); 150 matures at 250.
        w.data.transparent.height = 200;
        w.data.transparent.utxos = vec![
            utxo(100, 1, true),
            utxo(150, 20, true),
            utxo(180, 300, true),
            utxo(190, 4000, false),
        ];
        assert_eq!(w.immature_coinbase(), Some((320, 250)));
        w.data.transparent.height = 280;
        assert_eq!(w.immature_coinbase(), None);
    }

    #[test]
    fn shielded_recipient_refused() {
        // A real ZMR-format Sapling address (wallet HRP ntestsapling), the
        // same key material the other tests use; zcash_address's own encoder
        // stamps Zcash's HRPs, so the wallet's HRP is built by hand.
        let k = crate::sapling::SaplingKeys::from_seed(crate::params::ZcashCoin::Zecnero, Network::Testnet, &[7u8; 64]);
        let (_, a) = k.address_from(0).unwrap();
        let z = crate::sapling::encode_address(crate::params::ZcashCoin::Zecnero, Network::Testnet, &a);
        assert!(z.starts_with("ntestsapling1"), "{z}");
        assert!(matches!(
            keys::parse_destination(crate::params::ZcashCoin::Zecnero, Network::Testnet, &z),
            Err(WalletError::ShieldedNotSupported(_))
        ));
    }

    /// A send that is signed and never broadcast never leaves the wallet (API v2.4): a sync
    /// broadcasts a pending send again only once the caller has broadcast it. A pool that
    /// abandons a payout it signed, and pays the same balances again, relies on this. Fails if
    /// the sync gets the signed transaction from `sign_send`.
    #[test]
    fn a_sync_broadcasts_again_only_what_the_caller_broadcast() {
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        crate::params::set_regtest_nu1_height(None);
        crate::params::set_regtest_nu2_height(None);
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("wallet.bin");
        let net = Network::Regtest;
        let mut w = wallet_at_one(&p, net);
        w.set_auto_sync(false);
        scanned_with(&mut w, 200, vec![]);
        w.node = Some(NodeView {
            tip: 200,
            best_block_hash: None,
            verification_progress: None,
            peers: None,
            health: None,
            at: now(),
        });
        let own = w.addresses()[0].address.clone();
        let script = hex::encode(tx::p2pkh_script(&keys::hash160(&keys::pubkey_of(
            &w.keys[&own].sk,
        ))));
        let coin = |i: u8| StoredUtxo {
            node: NodeUtxo {
                address: own.clone(),
                txid: format!("{i:02x}").repeat(32),
                output_index: 0,
                script: script.clone(),
                satoshis: 100_000_000,
                height: 100,
            },
            coinbase: false,
        };
        w.data.transparent.utxos = vec![coin(1), coin(2), coin(3)];
        let to = "nmFjRjhupgdgVhG9GW8USBQyWhoJ84tLMND";
        let for_sync = |w: &mut Wallet| w.begin_sync().unwrap().pending;
        let sign = |w: &mut Wallet| {
            let preview = w.preview_send(to, 50_000_000).unwrap();
            w.sign_send(&preview).unwrap()
        };

        // Signed, not broadcast: a sync has nothing to send.
        let a = sign(&mut w);
        assert_eq!(
            for_sync(&mut w),
            [(a.txid.clone(), String::new(), a.expiry_height)]
        );

        // Broadcast through the wallet, outcome unknown (no node at 127.0.0.1:1): kept, and a
        // sync may send it again.
        let r = w.broadcast(&a);
        assert!(
            r.is_err() && !matches!(r, Err(WalletError::Rpc { .. })),
            "{r:?}"
        );
        assert_eq!(
            for_sync(&mut w),
            [(a.txid.clone(), a.raw_hex.clone(), a.expiry_height)]
        );

        // Broadcast without the wallet (`SignedTransaction::send`), then `record_broadcast`.
        let b = sign(&mut w);
        w.record_broadcast(&b, &Ok(b.txid.clone())).unwrap();
        let c = sign(&mut w);
        let refused = WalletError::Rpc {
            code: -26,
            message: "refused".into(),
        };
        w.record_broadcast(&c, &Err(refused)).unwrap();
        // Refused as too large (HTTP 413) before it reached the node: dropped, inputs free.
        let d = sign(&mut w);
        w.record_broadcast(&d, &Err(WalletError::TooLarge("HTTP 413".into())))
            .unwrap();
        assert_eq!(
            for_sync(&mut w),
            [
                (a.txid.clone(), a.raw_hex.clone(), a.expiry_height),
                (b.txid.clone(), b.raw_hex.clone(), b.expiry_height),
            ]
        );
    }

    /// Points `w` at a node at block `tip`, scanned and refreshed to it, with auto-sync off,
    /// and gives its first address a coin of each of `values`, mined at block 100 (not
    /// coinbase). Returns that address.
    pub(crate) fn with_coins(w: &mut Wallet, tip: u32, values: &[u64]) -> String {
        w.set_auto_sync(false);
        scanned_with(w, tip, vec![]);
        w.node = Some(NodeView {
            tip,
            best_block_hash: None,
            verification_progress: None,
            peers: None,
            health: None,
            at: now(),
        });
        let own = w.addresses()[0].address.clone();
        let utxos = values
            .iter()
            .enumerate()
            .map(|(i, v)| StoredUtxo {
                node: node_utxo(w, &own, &format!("{:064x}", i + 1), *v, 100),
                coinbase: false,
            })
            .collect();
        w.data.transparent.utxos = utxos;
        own
    }

    /// The node's record of output 0 of `txid`, paying `value` to `address` of `w` (P2PKH).
    fn node_utxo(w: &Wallet, address: &str, txid: &str, value: u64, height: u32) -> NodeUtxo {
        NodeUtxo {
            address: address.to_string(),
            txid: txid.to_string(),
            output_index: 0,
            script: hex::encode(tx::p2pkh_script(&keys::hash160(&keys::pubkey_of(
                &w.keys[address].sk,
            )))),
            satoshis: value,
            height,
        }
    }

    fn tx_info(txid: &str, height: Option<u32>, coinbase: bool) -> TxInfo {
        TxInfo {
            txid: txid.to_string(),
            height,
            time: None,
            coinbase,
            inputs: vec![],
            outputs: vec![],
            sapling_spends: 0,
            sapling_value_balance: 0,
            sent_to: vec![],
            orchard_actions: 0,
            orchard_value_balance: 0,
            ironwood_value_balance: 0,
            compact: false,
            pq: None,
        }
    }

    /// An Orchard note record for unit tests that never build a transaction.
    fn orchard_note(i: u8, value: u64, height: u32) -> crate::orchard_pool::OrchardNoteRec {
        crate::orchard_pool::OrchardNoteRec {
            txid: format!("{i:02x}").repeat(32),
            action_index: 0,
            height,
            value,
            internal: false,
            recipient: String::new(),
            rho: String::new(),
            rseed: String::new(),
            nullifier: hex::encode([i; 32]),
            memo: String::new(),
            witness: String::new(),
            spent_in: None,
            spent_height: None,
            note_version: 2,
        }
    }

    /// An Ironwood note record (NoteVersion::V3) for unit tests that never build a
    /// transaction.
    fn ironwood_note(i: u8, value: u64, height: u32) -> crate::orchard_pool::OrchardNoteRec {
        crate::orchard_pool::OrchardNoteRec {
            note_version: 3,
            ..orchard_note(i, value, height)
        }
    }

    /// A pending send of `txid` that spends the coins `inputs` and the notes `nullifiers`.
    fn pending(
        txid: &str,
        inputs: &[String],
        nullifiers: &[String],
        expiry_height: u32,
    ) -> PendingTx {
        PendingTx {
            txid: txid.to_string(),
            inputs: inputs.to_vec(),
            to: String::new(),
            amount: 0,
            fee: 0,
            change: 0,
            change_address: None,
            expiry_height,
            created: now(),
            nullifiers: nullifiers.to_vec(),
            shielded_change: 0,
            orchard_change: 0,
            ironwood_change: 0,
            raw_hex: String::new(),
        }
    }

    /// The scan state of `w`, moved to block `height` with these Orchard notes and these
    /// transactions added.
    fn scan_at(
        w: &Wallet,
        height: u32,
        orchard_notes: Vec<crate::orchard_pool::OrchardNoteRec>,
        txs: Vec<TxInfo>,
    ) -> crate::sapling::SaplingState {
        let mut st = w.data.sapling.clone().unwrap();
        st.tip = Some(crate::sapling::ScanPoint {
            height,
            block_hash: String::new(),
            tree: String::new(),
            notes: st.notes().to_vec(),
            orchard_tree: String::new(),
            orchard_notes,
            ironwood_tree: String::new(),
            ironwood_notes: vec![],
            pq_coins: None,
            pq_history: false,
        });
        for t in txs {
            st.txs.insert(t.txid.clone(), t);
        }
        st
    }

    #[test]
    fn pq_history_keeps_net_fee_and_payee_after_pending_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = wallet_at_one(&dir.path().join("wallet.bin"), Network::Regtest);
        let change = w.order[0].clone();
        let payee = "external-payee".to_owned();
        let mut receive = TxInfo::compact("receive".into(), 10, 1);
        receive.pq = Some(crate::sapling::PqActivity { received: 500, spent: 0, fee: None });
        let mut spend = TxInfo::compact("spend".into(), 11, 1);
        spend.pq = Some(crate::sapling::PqActivity { received: 0, spent: 500, fee: None });
        w.data.sapling = Some(scan_at(&w, 11, vec![], vec![receive, spend.clone()]));

        let mut p = pending("spend", &[], &[], 50);
        p.to = payee.clone();
        p.amount = 300;
        p.fee = 10;
        p.change = 190;
        w.data.pending.push(p);
        let check = |w: &Wallet| {
            let entries = w.local_history(10);
            assert_eq!(entries.len(), 2);
            assert_eq!((entries[0].height, entries[0].net, entries[0].fee), (Some(11), -310, Some(10)));
            assert_eq!(entries[0].counterparties, vec![payee.clone()]);
            assert!(!entries[0].shielded);
            assert_eq!((entries[1].net, entries[1].fee), (500, None));
        };
        check(&w);

        let mut full = tx_info("spend", Some(11), false);
        full.pq = Some(crate::sapling::PqActivity { fee: Some(10), ..Default::default() });
        full.outputs = vec![(300, Some(payee.clone())), (190, Some(change))];
        // A legacy address RPC record for change takes precedence over the compact
        // metadata, but must not hide PQ attribution from the scan.
        w.data.transparent.txs.insert(full.txid.clone(), full);
        w.data.pending.clear();
        check(&w);
    }

    /// The transparent answer of a round: the node at `tip` lists `utxos`, and `txs` with their
    /// details.
    fn fetch(tip: u32, utxos: Vec<NodeUtxo>, txs: Vec<TxInfo>) -> sync::TransparentFetch {
        let mut txids: Vec<String> = txs.iter().map(|t| t.txid.clone()).collect();
        for u in &utxos {
            if !txids.contains(&u.txid) {
                txids.push(u.txid.clone());
            }
        }
        sync::TransparentFetch {
            tip,
            used: vec![],
            txids,
            utxos,
            fetched: txs,
        }
    }

    /// What `SyncJob::run` hands `finish_sync` for a round with the node at `tip`: the
    /// transparent answer, the scan state (None: the wallet's own, unchanged) and the mempool.
    fn round(
        w: &Wallet,
        tip: u32,
        transparent: Option<Result<sync::TransparentFetch>>,
        sapling: Option<crate::sapling::SaplingState>,
        mempool: Option<HashSet<String>>,
    ) -> SyncOutcome {
        let sapling = sapling.unwrap_or_else(|| w.data.sapling.clone().unwrap());
        let scanned_to = sapling.scanned_height().unwrap_or(0);
        SyncOutcome {
            probe: Ok(sync::Probe {
                view: NodeView {
                    tip,
                    best_block_hash: None,
                    verification_progress: None,
                    peers: None,
                    health: None,
                    at: now(),
                },
                chain: "test".into(),
            }),
            transparent,
            mempool,
            sapling,
            sapling_gen: w.sapling_gen,
            scan: Some(Ok(crate::sapling::ScanReport {
                scanned_to,
                rewound_from: None,
                new_notes: 0,
                done: scanned_to == tip,
            })),
            rpc: w.data.rpc.clone(),
            sync_source: w.data.sync_source,
            sync_indexer_url: w.data.sync_indexer_url.clone(),
        }
    }

    /// A Regtest wallet with no NU1 or NU2 scheduled.
    pub(crate) fn regtest_wallet(dir: &std::path::Path) -> Wallet {
        crate::params::set_regtest_nu1_height(None);
        crate::params::set_regtest_nu2_height(None);
        let net = Network::Regtest;
        // `Wallet::create` with no birthday asks the node for the tip (a new wallet
        // scans from the current block, not from genesis). These tests have no node
        // (`offline` points at 127.0.0.1:1), so state the birthday explicitly: the
        // regtest chains these tests build start at height 1, so 1 is "from the start".
        Wallet::create_for_with_birthday(
            crate::params::ZcashCoin::Zecnero,
            &dir.join("w.wallet"),
            "pw",
            net,
            offline(net),
            Some(1),
        )
        .unwrap()
        .0
    }

    /// A round drops a pending send once it has expired: the tip, the scan and the transparent
    /// state at its expiry height or past it, and the node's mempool known not to hold it. A
    /// mined send stays while the scan or the transparent state lacks its block, and is gone
    /// once its block is final in both. Until then the send stays and its inputs stay locked,
    /// so a send whose fate is unknown is never spent twice.
    #[test]
    fn a_sync_settles_a_pending_send_only_when_it_is_sure() {
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let mut w = regtest_wallet(dir.path());
        let own = with_coins(&mut w, 200, &[100_000_000]);
        let coin = node_utxo(&w, &own, &format!("{:064x}", 1), 100_000_000, 100);
        let coin_tx = || tx_info(&coin.txid, Some(100), false);
        let has = |w: &Wallet, txid: &str| w.data.pending.iter().any(|p| p.txid == txid);

        // Expired: only with everything at the expiry height and the mempool known.
        let sent = "ab".repeat(32);
        w.data
            .pending
            .push(pending(&sent, &[coin_key(&coin)], &[], 240));
        assert!(w.spendable_coins().is_empty());
        let none = HashSet::new();
        let holds = HashSet::from([sent.clone()]);
        for (tip, scanned, t_tip, mempool, why) in [
            (239, 239, 239, Some(none.clone()), "below the expiry height"),
            (240, 240, 240, None, "no mempool answer"),
            (240, 240, 240, Some(holds), "still in the mempool"),
            (240, 239, 240, Some(none.clone()), "the scan is behind"),
            (
                240,
                240,
                239,
                Some(none.clone()),
                "the transparent state is behind",
            ),
        ] {
            let out = round(
                &w,
                tip,
                Some(Ok(fetch(t_tip, vec![coin.clone()], vec![coin_tx()]))),
                Some(scan_at(&w, scanned, vec![], vec![])),
                mempool,
            );
            let _ = w.finish_sync(out);
            assert!(has(&w, &sent), "{why}");
            assert!(
                w.spendable_coins().is_empty(),
                "{why}: the input stays locked"
            );
        }
        let out = round(
            &w,
            240,
            Some(Ok(fetch(240, vec![coin.clone()], vec![coin_tx()]))),
            Some(scan_at(&w, 240, vec![], vec![])),
            Some(none),
        );
        w.finish_sync(out).unwrap();
        assert!(!has(&w, &sent));
        assert_eq!(w.spendable_coins().len(), 1, "the input is free again");

        // Mined in block 241: kept while the scan is a block behind, mempool or not.
        let mined = "cd".repeat(32);
        w.data.pending.push(pending(
            &mined,
            &[format!("{}:0", "ef".repeat(32))],
            &[],
            300,
        ));
        let t = |tip| {
            fetch(
                tip,
                vec![coin.clone()],
                vec![coin_tx(), tx_info(&mined, Some(241), false)],
            )
        };
        let out = round(
            &w,
            241,
            Some(Ok(t(241))),
            Some(scan_at(&w, 240, vec![], vec![])),
            None,
        );
        let _ = w.finish_sync(out);
        assert!(has(&w, &mined), "the scan is a block behind");
        let fin = 241 + crate::sapling::REORG_DEPTH;
        let out = round(
            &w,
            fin,
            Some(Ok(t(fin))),
            Some(scan_at(&w, fin, vec![], vec![])),
            None,
        );
        w.finish_sync(out).unwrap();
        assert!(!has(&w, &mined), "its block is final");
        // Saved: a reopened wallet has no pending send either.
        drop(w);
        let w = Wallet::open(&dir.path().join("w.wallet"), "pw").unwrap();
        assert!(w.data.pending.is_empty());
    }

    fn coin_key(u: &NodeUtxo) -> String {
        format!("{}:{}", u.txid, u.output_index)
    }

    /// A node more than `REORG_DEPTH` blocks below the wallet's transparent state is lagging:
    /// the round says so (`NotSynced`) and keeps the wallet's coins instead of taking the
    /// lagging node's view of them. Within reorg reach the node's view is taken.
    #[test]
    fn a_lagging_node_does_not_replace_the_transparent_state() {
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let mut w = regtest_wallet(dir.path());
        with_coins(&mut w, 200, &[100_000_000, 5_000]);
        let behind = 200 - crate::sapling::REORG_DEPTH - 1;
        let out = round(
            &w,
            behind,
            Some(Ok(fetch(behind, vec![], vec![]))),
            None,
            None,
        );
        assert!(matches!(w.finish_sync(out), Err(WalletError::NotSynced(_))));
        assert_eq!(
            (w.data.transparent.height, w.data.transparent.utxos.len()),
            (200, 2)
        );
        let reach = 200 - crate::sapling::REORG_DEPTH;
        let out = round(
            &w,
            reach,
            Some(Ok(fetch(reach, vec![], vec![]))),
            None,
            None,
        );
        w.finish_sync(out).unwrap();
        assert_eq!(
            (w.data.transparent.height, w.data.transparent.utxos.len()),
            (reach, 0)
        );
    }

    /// What a round takes from the node's list of coins: P2PKH outputs to this wallet's own
    /// keys only, none from a block above the tip the node reported (a caching node may list
    /// them), and a coin whose transaction details are missing counts as coinbase, the
    /// stricter case.
    #[test]
    fn a_sync_keeps_only_coins_this_wallet_can_spend() {
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let mut w = regtest_wallet(dir.path());
        let own = with_coins(&mut w, 200, &[]);
        let good = node_utxo(&w, &own, &"01".repeat(32), 1_000, 150);
        let newer = node_utxo(&w, &own, &"02".repeat(32), 2_000, 201);
        let mut p2sh = node_utxo(&w, &own, &"03".repeat(32), 3_000, 150);
        p2sh.script = hex::encode([&[0xa9u8, 0x14][..], &[7; 20], &[0x87]].concat());
        let mut other_key = node_utxo(&w, &own, &"04".repeat(32), 4_000, 150);
        other_key.script = hex::encode(tx::p2pkh_script(&[7; 20]));
        let mut not_ours = node_utxo(&w, &own, &"05".repeat(32), 5_000, 150);
        not_ours.address = "nmFjRjhupgdgVhG9GW8USBQyWhoJ84tLMND".into();
        let no_details = node_utxo(&w, &own, &"06".repeat(32), 6_000, 50);
        let t = fetch(
            200,
            vec![good.clone(), newer, p2sh, other_key, not_ours, no_details],
            vec![tx_info(&good.txid, Some(150), false)],
        );
        w.finish_sync(round(&w, 200, Some(Ok(t)), None, None))
            .unwrap();
        let kept: Vec<(u64, bool)> = w
            .data
            .transparent
            .utxos
            .iter()
            .map(|u| (u.node.satoshis, u.coinbase))
            .collect();
        assert_eq!(kept, [(1_000, false), (6_000, true)]);
        let b = w.local_balance();
        assert_eq!((b.spendable, b.coinbase_shield_only), (1_000, 6_000));
    }

    /// A round that began before a rescan or before a change of node is not applied: its scan
    /// state is dropped and the round is not done; with other node settings it is refused.
    #[test]
    fn a_round_from_before_a_rescan_or_a_node_change_is_not_applied() {
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let mut w = regtest_wallet(dir.path());
        with_coins(&mut w, 200, &[]);
        let ahead = scan_at(&w, 210, vec![], vec![]);
        let out = round(
            &w,
            210,
            Some(Ok(fetch(210, vec![], vec![]))),
            Some(ahead.clone()),
            None,
        );
        w.reset_scan(None).unwrap();
        let r = w.finish_sync(out).unwrap();
        assert!(!r.done);
        assert_eq!(w.sync_state().scanned_height, None);

        let mut out = round(
            &w,
            210,
            Some(Ok(fetch(210, vec![], vec![]))),
            Some(ahead),
            None,
        );
        out.rpc.url = "http://127.0.0.1:2".into();
        assert!(matches!(
            w.finish_sync(out),
            Err(WalletError::Internal(m)) if m.contains("node settings changed")
        ));
        assert_eq!(w.sync_state().scanned_height, None);
    }

    /// Gap limit: a round that finds a look-ahead address used derives every address of that
    /// chain up to it, the ones the round looked ahead with, and is not done (their
    /// transactions are fetched in the next round). They are saved.
    #[test]
    fn a_used_look_ahead_address_is_derived_with_the_ones_before_it() {
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let mut w = regtest_wallet(dir.path());
        with_coins(&mut w, 200, &[]);
        let (e, i) = (w.data.next_external, w.data.next_internal);
        let ahead = w.begin_sync().unwrap().lookahead;
        let looked = |chain: Chain, n: u32| {
            ahead
                .iter()
                .find(|(c, k, _)| *c == chain && *k == n)
                .map(|(_, _, a)| a.clone())
                .unwrap()
        };
        let mut t = fetch(200, vec![], vec![]);
        t.used = vec![(Chain::External, e + 2), (Chain::Internal, i)];
        let r = w
            .finish_sync(round(&w, 200, Some(Ok(t)), None, None))
            .unwrap();
        assert_eq!((r.new_addresses, r.done), (4, false));
        assert_eq!((w.data.next_external, w.data.next_internal), (e + 3, i + 1));
        drop(w);
        let w = Wallet::open(&dir.path().join("w.wallet"), "pw").unwrap();
        let have: Vec<String> = w.addresses().into_iter().map(|a| a.address).collect();
        for a in [looked(Chain::External, e + 2), looked(Chain::Internal, i)] {
            assert!(have.contains(&a), "{a}");
        }
    }

    /// After a node refused a transaction as too large (HTTP 413), the shielded plans take at
    /// most `input_cap` inputs of each pool (API v4.5): a shield, or a sweep to a shielded
    /// address, the largest that many coins; a payment that many notes, refused when they do
    /// not cover it.
    #[test]
    fn shielded_plans_keep_to_the_input_cap() {
        use crate::shield::{PlannedPayment, Recipient};
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let mut w = wallet_before_nu2(dir.path());
        with_coins(&mut w, 120, &[300_000_000, 200_000_000, 100_000_000]);
        let ua = w.unified_address().unwrap().address;
        assert_eq!(w.preview_shield().unwrap().inputs, 3);
        while w.input_cap() > 2 {
            w.halve_input_cap().unwrap();
        }
        assert_eq!(w.input_cap(), 2);
        let p = w.preview_shield().unwrap();
        assert_eq!((p.inputs, p.total_in), (2, 500_000_000));
        let p = w.preview_sweep(&ua).unwrap();
        assert_eq!((p.inputs, p.total_in), (2, 500_000_000));

        let notes: Vec<_> = (1..=3)
            .map(|i| orchard_note(i, u64::from(i) * 100_000_000, 100))
            .collect();
        let pay = |amount| {
            vec![PlannedPayment {
                recipient: Recipient::Orchard {
                    address: ua.clone(),
                    memo_hex: String::new(),
                },
                amount,
            }]
        };
        let plan = w
            .select_shielded_payments(&[], &[], &notes, &[], pay(400_000_000))
            .unwrap();
        assert_eq!(plan.orchard_notes.len(), 2);
        assert!(matches!(
            w.select_shielded_payments(&[], &[], &notes, &[], pay(550_000_000)),
            Err(WalletError::InsufficientFunds {
                spendable: 600_000_000,
                ..
            })
        ));
        // Session-only: a reopened wallet starts from `tx::MAX_INPUTS` again.
        drop(w);
        let w = Wallet::open(&dir.path().join("d.wallet"), "pw").unwrap();
        assert_eq!(w.input_cap(), tx::MAX_INPUTS);
        crate::params::set_regtest_nu1_height(None);
        crate::params::set_regtest_nu2_height(None);
    }

    /// Orchard and Ironwood notes are one spendable set in the selector: a payment may
    /// spend both in one transaction, and each note is recorded in the plan under its own
    /// pool so `shield::build` spends it against the right anchor.
    #[test]
    fn selector_spends_orchard_and_ironwood_notes_together() {
        use crate::shield::{PlannedPayment, Recipient};
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let w = wallet_before_nu2(dir.path());
        let ua = w.unified_address().unwrap().address;
        let onotes = vec![orchard_note(1, 300_000_000, 100)];
        let inotes = vec![ironwood_note(2, 400_000_000, 100)];
        let pay = |amount| {
            vec![PlannedPayment {
                recipient: Recipient::Orchard {
                    address: ua.clone(),
                    memo_hex: String::new(),
                },
                amount,
            }]
        };
        // Needs both notes: the larger Ironwood note first, then the Orchard one.
        let plan = w
            .select_shielded_payments(&[], &[], &onotes, &inotes, pay(500_000_000))
            .unwrap();
        assert_eq!(plan.orchard_notes.len(), 1);
        assert_eq!(plan.ironwood_notes.len(), 1);
        // Each note is tagged by pool: the Orchard note stays in `orchard_notes` and the
        // Ironwood note in `ironwood_notes`, never the same list.
        assert_eq!(plan.orchard_notes[0].nullifier, hex::encode([1; 32]));
        assert_eq!(plan.ironwood_notes[0].nullifier, hex::encode([2; 32]));
        // Either pool alone is enough for a small payment.
        let plan = w
            .select_shielded_payments(&[], &[], &onotes, &inotes, pay(200_000_000))
            .unwrap();
        assert_eq!(plan.ironwood_notes.len(), 1);
        assert!(plan.orchard_notes.is_empty());
        crate::params::set_regtest_nu1_height(None);
        crate::params::set_regtest_nu2_height(None);
    }

    /// The method and parameters of each request a `recording_node` answered.
    type Requests = std::sync::Arc<std::sync::Mutex<Vec<(String, serde_json::Value)>>>;

    /// A node on 127.0.0.1 that answers one request per connection with the next of `results`
    /// (JSON-RPC results), and records the method and parameters of each request.
    fn recording_node(results: Vec<serde_json::Value>) -> (String, Requests) {
        use std::io::{BufRead, BufReader, Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
        let log = seen.clone();
        std::thread::spawn(move || {
            for result in results {
                let Ok((s, _)) = l.accept() else { return };
                let mut r = BufReader::new(s);
                let (mut line, mut len) = (String::new(), 0);
                while r.read_line(&mut line).is_ok_and(|n| n > 2) {
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                    line.clear();
                }
                let mut body = vec![0; len];
                let _ = r.read_exact(&mut body);
                let req: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
                let method = req["method"].as_str().unwrap_or_default().to_string();
                log.lock().unwrap().push((method, req["params"].clone()));
                let body = serde_json::json!({"jsonrpc": "2.0", "id": req["id"], "result": result})
                    .to_string();
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = r.get_mut().write_all((head + &body).as_bytes());
            }
        });
        (url, seen)
    }

    /// A sync round broadcasts a pending send again only when the node has dropped it: the
    /// caller broadcast it (its signed transaction is on file), the scan is at the node's tip,
    /// and the send is neither mined, nor in the mempool, nor expired. Otherwise the round
    /// sends nothing.
    #[test]
    fn a_sync_round_broadcasts_again_only_a_dropped_send() {
        use serde_json::json;
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let mut w = regtest_wallet(dir.path());
        with_coins(&mut w, 200, &[]);
        let txid = "ab".repeat(32);
        let next = format!(
            "{:08x}",
            u32::from(crate::params::branch_id_for(crate::params::ZcashCoin::Zecnero, Network::Regtest, 201))
        );
        let mut round_with = |raw: &str, expiry: u32, mempool: &[&String], mined: Option<u32>| {
            let (url, seen) = recording_node(vec![
                json!({"chain": "test", "blocks": 200, "consensus": {"nextblock": next}}),
                json!([]),
                json!(mempool),
                json!("cd".repeat(32)),
                json!(txid),
            ]);
            let mut job = w.begin_sync().unwrap();
            job.rpc = RpcConfig {
                url,
                cookie_path: None,
                timeout_secs: 15,
                mode: NodeMode::OwnNode,
                socks_proxy_url: None,
            };
            job.check_genesis = false;
            job.known.clear();
            job.lookahead.clear();
            job.pending = vec![(txid.clone(), raw.to_string(), expiry)];
            job.sapling.tip = Some(crate::sapling::ScanPoint {
                height: 200,
                block_hash: "cd".repeat(32),
                tree: String::new(),
                notes: vec![],
                orchard_tree: "00".into(),
                orchard_notes: vec![],
                ironwood_tree: "00".into(),
                ironwood_notes: vec![],
                pq_coins: None,
            pq_history: false,
            });
            if let Some(h) = mined {
                job.sapling
                    .txs
                    .insert(txid.clone(), tx_info(&txid, Some(h), false));
            }
            let out = job.run(None);
            assert!(out.probe.is_ok() && matches!(out.scan, Some(Ok(_))));
            seen
        };
        let methods = |calls: &[(String, serde_json::Value)]| {
            calls.iter().map(|(m, _)| m.clone()).collect::<Vec<_>>()
        };
        let read_only = [
            "getblockchaininfo",
            "getpeerinfo",
            "getrawmempool",
            "getblockhash",
        ];

        let calls = round_with("00ff", 240, &[], None).lock().unwrap().clone();
        assert_eq!(
            methods(&calls),
            [&read_only[..], &["sendrawtransaction"]].concat()
        );
        assert_eq!(calls[4].1, json!(["00ff"]));
        let other = "ef".repeat(32);
        let calls = round_with("00ff", 240, &[&other], None)
            .lock()
            .unwrap()
            .clone();
        assert_eq!(calls.len(), 5, "another transaction in the mempool");
        for (raw, expiry, in_mempool, mined, why) in [
            ("", 240, false, None, "signed and never broadcast"),
            ("00ff", 240, true, None, "in the mempool"),
            ("00ff", 200, false, None, "expired"),
            ("00ff", 240, false, Some(199), "mined"),
        ] {
            let mempool = if in_mempool { vec![&txid] } else { vec![] };
            let calls = round_with(raw, expiry, &mempool, mined)
                .lock()
                .unwrap()
                .clone();
            assert_eq!(methods(&calls), read_only, "{why}");
        }
    }

    /// `sign_send` signs exactly what was previewed, or nothing: a changed preview, one older
    /// than `PREVIEW_TTL_SECS`, one whose coin another signed send now holds, or one whose
    /// change address a sync handed out in the meantime, is `PreviewStale` and leaves no
    /// pending send. A preview is used up by the attempt.
    #[test]
    fn sign_send_refuses_a_preview_that_no_longer_holds() {
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let mut w = regtest_wallet(dir.path());
        with_coins(&mut w, 200, &[100_000_000, 100_000_000]);
        let to = "nmFjRjhupgdgVhG9GW8USBQyWhoJ84tLMND";
        let stale = |r: Result<SignedTransaction>| matches!(r, Err(WalletError::PreviewStale(_)));

        let p = w.preview_send(to, 10_000_000).unwrap();
        let mut changed = p.clone();
        changed.amount += 1;
        assert!(stale(w.sign_send(&changed)));
        assert!(stale(w.sign_send(&p)), "used up by the refused attempt");

        let p = w.preview_send(to, 10_000_000).unwrap();
        w.previews.get_mut(&p.id).unwrap().created -= PREVIEW_TTL_SECS + 1;
        assert!(stale(w.sign_send(&p)));

        // Both take the larger coin; the first one signed holds it.
        let a = w.preview_send(to, 10_000_000).unwrap();
        let b = w.preview_send(to, 10_000_000).unwrap();
        w.sign_send(&a).unwrap();
        assert!(stale(w.sign_send(&b)));
        assert_eq!(w.data.pending.len(), 1);

        // A sync finds the change address the preview chose already used, and derives it.
        let p = w.preview_send(to, 10_000_000).unwrap();
        let utxos: Vec<NodeUtxo> = w
            .data
            .transparent
            .utxos
            .iter()
            .map(|u| u.node.clone())
            .collect();
        let txs = utxos
            .iter()
            .map(|u| tx_info(&u.txid, Some(u.height), false))
            .collect();
        let mut t = fetch(200, utxos, txs);
        t.used = vec![(Chain::Internal, w.data.next_internal)];
        w.finish_sync(round(&w, 200, Some(Ok(t)), None, None))
            .unwrap();
        assert!(matches!(
            w.sign_send(&p),
            Err(WalletError::PreviewStale(m)) if m.contains("change index")
        ));
        assert_eq!(w.data.pending.len(), 1);
    }

    /// A sync failure during `sign_send` does not use the preview up: the wallet stays
    /// as it was, and signing again once the node answers signs the same preview.
    #[test]
    fn a_failed_sync_does_not_consume_the_preview() {
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let mut w = regtest_wallet(dir.path());
        with_coins(&mut w, 200, &[100_000_000]);
        let to = "nmFjRjhupgdgVhG9GW8USBQyWhoJ84tLMND";

        let p = w.preview_send(to, 10_000_000).unwrap();
        // Auto-sync against the unreachable offline node fails before signing.
        w.set_auto_sync(true);
        let r = w.sign_send(&p);
        assert!(r.is_err());
        assert!(!matches!(r, Err(WalletError::PreviewStale(_))));
        assert!(w.previews.contains_key(&p.id), "preview kept after a failed sync");

        w.set_auto_sync(false);
        w.sign_send(&p).unwrap();
        assert_eq!(w.data.pending.len(), 1);
    }

    /// Abandoned previews do not accumulate: a preview older than PREVIEW_TTL_SECS is
    /// dropped when the next one is made, while a fresh one is kept.
    #[test]
    fn expired_previews_are_swept_when_a_new_one_is_made() {
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let mut w = regtest_wallet(dir.path());
        with_coins(&mut w, 200, &[100_000_000]);
        let to = "nmFjRjhupgdgVhG9GW8USBQyWhoJ84tLMND";

        let old = w.preview_send(to, 10_000_000).unwrap();
        w.previews.get_mut(&old.id).unwrap().created -= PREVIEW_TTL_SECS + 1;
        let fresh = w.preview_send(to, 10_000_000).unwrap();

        assert!(!w.previews.contains_key(&old.id), "expired preview swept");
        assert!(w.previews.contains_key(&fresh.id), "fresh preview kept");
    }

    /// A wallet file v1 (zecnero-wallet 0.2.x) is migrated by `open`: first a byte-for-byte
    /// copy at `<wallet>.v1.bak`, then a v2 file whose shielded scan starts again from the
    /// birthday (a v1 checkpoint has no Orchard tree), keeping the keys, addresses,
    /// diversifiers, labels, imported keys, pending sends and the transparent state. A v2 file
    /// is not migrated again and the copy is never replaced; a newer file is refused untouched.
    #[test]
    fn a_v1_file_is_migrated_once_and_its_copy_kept() {
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let net = Network::Regtest;
        let p = dir.path().join("w.wallet");
        let mut w = regtest_wallet(dir.path());
        let own = with_coins(&mut w, 200, &[100_000_000]);
        w.new_receive_address().unwrap();
        let z = w.new_sapling_address().unwrap().address;
        w.import_wif(
            "cMahea7zqjxrtgAbB7LSGbcQUr1uX1ojuat9jZodMN87JcbXMTcA",
            Some("imported".into()),
        )
        .unwrap();
        w.data.labels.insert(own.clone(), "mining".into());
        w.data.sapling.as_mut().unwrap().birthday = 50;
        scanned_with(&mut w, 200, vec![sapling_note(1, 300_000_000, 120)]);
        w.data.pending.push(pending(
            &"ab".repeat(32),
            &[format!("{}:0", "ef".repeat(32))],
            &[],
            240,
        ));
        w.save().unwrap();
        let addresses: Vec<(String, Option<String>)> = w
            .addresses()
            .into_iter()
            .map(|a| (a.address, a.label))
            .collect();
        let st = w.data.sapling.as_ref().unwrap();
        let (next, cur) = (st.next_diversifier, st.current_diversifier);
        drop(w);

        // As 0.2.x wrote it: format v1, checkpoints without Orchard state, its own fields.
        let (_, pt) = storage::read_encrypted(&p, "pw").unwrap();
        let mut v: serde_json::Value = serde_json::from_slice(&pt).unwrap();
        let tip = v["sapling"]["tip"].as_object_mut().unwrap();
        tip.remove("orchard_tree");
        tip.remove("orchard_notes");
        v["regtest_coinbase_spendable"] = true.into();
        storage::write_encrypted_as(&p, net, "pw", &serde_json::to_vec(&v).unwrap(), 1).unwrap();
        let v1 = std::fs::read(&p).unwrap();

        let w = Wallet::open(&p, "pw").unwrap();
        let bak = dir.path().join("w.wallet.v1.bak");
        assert_eq!(std::fs::read(&bak).unwrap(), v1);
        assert_eq!(
            storage::read_encrypted_versioned(&p, "pw").unwrap().1,
            storage::VERSION
        );
        let st = w.data.sapling.as_ref().unwrap();
        assert_eq!(
            (
                st.birthday,
                st.scanned_height(),
                st.next_diversifier,
                st.current_diversifier
            ),
            (50, None, next, cur)
        );
        assert!(st.txs.is_empty() && st.history.is_empty());
        let kept: Vec<(String, Option<String>)> = w
            .addresses()
            .into_iter()
            .map(|a| (a.address, a.label))
            .collect();
        assert_eq!(kept, addresses);
        assert_eq!(w.sapling_address().unwrap().address, z);
        assert_eq!(w.data.labels.get(&own).map(String::as_str), Some("mining"));
        assert_eq!(w.data.pending.len(), 1);
        assert_eq!(
            (w.data.transparent.height, w.data.transparent.utxos.len()),
            (200, 1)
        );
        assert!(!w.transparent_coinbase_spendable());
        drop(w);

        // Opened again: a v2 file, so a scan made since stays; the copy stays the v1 file.
        let mut w = Wallet::open(&p, "pw").unwrap();
        scanned_with(&mut w, 200, vec![]);
        w.save().unwrap();
        drop(w);
        let w = Wallet::open(&p, "pw").unwrap();
        assert_eq!(w.sync_state().scanned_height, Some(200));
        assert_eq!(std::fs::read(&bak).unwrap(), v1);
        drop(w);

        // A file newer than this version writes is refused and left as it is.
        let (_, pt) = storage::read_encrypted(&p, "pw").unwrap();
        storage::write_encrypted_as(&p, net, "pw", &pt, storage::VERSION + 1).unwrap();
        let newer = std::fs::read(&p).unwrap();
        assert!(matches!(
            Wallet::open(&p, "pw"),
            Err(WalletError::UnsupportedWalletVersion(v)) if v == storage::VERSION + 1
        ));
        assert_eq!(std::fs::read(&p).unwrap(), newer);
    }

    /// A v2 file (zecnero-wallet 0.2.x API v4, the Orchard-capable format) opens and is
    /// rewritten as the current version with its checkpoints intact: no scan reset, no
    /// `.v1.bak` copy (that is the v1 path only), and the same keys and addresses.
    #[test]
    fn a_v2_file_is_bumped_without_a_scan_reset() {
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let net = Network::Regtest;
        let p = dir.path().join("w.wallet");
        let mut w = regtest_wallet(dir.path());
        with_coins(&mut w, 200, &[100_000_000]);
        scanned_with(&mut w, 200, vec![sapling_note(1, 300_000_000, 120)]);
        w.save().unwrap();
        let scanned = w.sync_state().scanned_height;
        let addresses: Vec<String> = w.addresses().into_iter().map(|a| a.address).collect();
        drop(w);

        // Rewrite the file as a v2 file: same payload, header version 2 (what 0.2.x wrote).
        let (_, pt) = storage::read_encrypted(&p, "pw").unwrap();
        storage::write_encrypted_as(&p, net, "pw", &pt, 2).unwrap();
        assert_eq!(
            storage::read_encrypted_versioned(&p, "pw").unwrap().1,
            2
        );

        let w = Wallet::open(&p, "pw").unwrap();
        // Bumped to the current version, no v1 backup copy created.
        assert_eq!(
            storage::read_encrypted_versioned(&p, "pw").unwrap().1,
            storage::VERSION
        );
        assert!(!dir.path().join("w.wallet.v1.bak").exists());
        // Checkpoints intact: the scan height is kept (no reset to birthday).
        assert_eq!(w.sync_state().scanned_height, scanned);
        assert_eq!(
            w.addresses().into_iter().map(|a| a.address).collect::<Vec<_>>(),
            addresses
        );
    }

    /// After a node refused a transaction as too large (HTTP 413), every plan spends at most
    /// `input_cap` inputs (API v4.5), transparent sends and sweeps too: a sweep takes the
    /// largest that many coins, and a send they do not cover is refused. Fails if a
    /// transparent plan still takes up to `tx::MAX_INPUTS` coins: the CLI's retry then signs
    /// the same transaction again, down to an input cap of one.
    #[test]
    fn transparent_plans_keep_to_the_input_cap() {
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let mut w = regtest_wallet(dir.path());
        let own = with_coins(&mut w, 200, &[300_000_000, 200_000_000, 100_000_000]);
        let to = "nmFjRjhupgdgVhG9GW8USBQyWhoJ84tLMND";
        // Refused as too large: it never reached the node, so its inputs are free at once.
        let p = w.preview_sweep(to).unwrap();
        assert_eq!(p.inputs, 3);
        let s = w.sign_send(&p).unwrap();
        w.record_broadcast(&s, &Err(WalletError::TooLarge("HTTP 413".into())))
            .unwrap();
        while w.input_cap() > 2 {
            w.halve_input_cap().unwrap();
        }
        let p = w.preview_sweep(to).unwrap();
        assert_eq!((p.inputs, p.total_in), (2, 500_000_000));
        let p = w.preview_sweep_from(&own, to).unwrap();
        assert_eq!((p.inputs, p.total_in), (2, 500_000_000));
        let p = w.preview_send(to, 400_000_000).unwrap();
        assert_eq!((p.inputs, p.total_in), (2, 500_000_000));
        assert!(matches!(
            w.preview_send(to, 550_000_000),
            Err(WalletError::TooManyInputs { max: 2 })
        ));
    }

    /// A pending send's change counts once in the balance: as pending until the wallet's own
    /// state has its block, then as a coin or a note. The pending entry stays at least until
    /// both the scan and the transparent state include the block (its inputs stay locked),
    /// so in between the change is already there: a transparent send's change coin while the
    /// scan is a block behind, an Orchard send's change note when the transparent refresh
    /// failed. Fails if the balance counts that change twice.
    #[test]
    fn pending_change_counts_once() {
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let mut w = regtest_wallet(dir.path());
        with_coins(&mut w, 200, &[100_000_000]);
        let to = "nmFjRjhupgdgVhG9GW8USBQyWhoJ84tLMND";

        // Transparent: 0.5 ZMR out, the rest less the fee back as change, mined in block 201.
        let p = w.preview_send(to, 50_000_000).unwrap();
        let s = w.sign_send(&p).unwrap();
        let change = 100_000_000 - 50_000_000 - p.fee;
        assert_eq!(p.change, change);
        assert_eq!(w.local_balance().total, change);
        let change_address = p.change_address.clone().unwrap();
        let mined = |w: &Wallet, tip: u32| {
            let mut u = node_utxo(w, &change_address, &s.txid, change, 201);
            u.output_index = 1;
            fetch(tip, vec![u], vec![tx_info(&s.txid, Some(201), false)])
        };
        let out = round(
            &w,
            201,
            Some(Ok(mined(&w, 201))),
            Some(scan_at(&w, 200, vec![], vec![])),
            Some(HashSet::new()),
        );
        w.finish_sync(out).unwrap();
        assert_eq!(w.data.pending.len(), 1, "the scan is a block behind");
        let b = w.local_balance();
        assert_eq!(
            (b.spendable, b.pending_incoming, b.total),
            (change, 0, change)
        );
        let out = round(
            &w,
            201,
            Some(Ok(mined(&w, 201))),
            Some(scan_at(&w, 201, vec![], vec![])),
            Some(HashSet::new()),
        );
        w.finish_sync(out).unwrap();
        assert_eq!(w.local_balance().total, change);

        // Orchard: 0.3 ZMR out of a 1 ZMR note, its change note mined in block 202.
        w.data.sapling = Some(scan_at(
            &w,
            201,
            vec![orchard_note(1, 100_000_000, 150)],
            vec![],
        ));
        assert_eq!(w.local_balance().total, change + 100_000_000);
        let sent = "cd".repeat(32);
        let z_change = 100_000_000 - 30_000_000 - 15_000;
        let mut send = pending(&sent, &[], &[hex::encode([1u8; 32])], 240);
        send.orchard_change = z_change;
        w.data.pending.push(send);
        assert_eq!(w.local_balance().total, change + z_change);
        let mut spent = orchard_note(1, 100_000_000, 150);
        spent.spent_in = Some(sent.clone());
        spent.spent_height = Some(202);
        let scanned = scan_at(
            &w,
            202,
            vec![spent, orchard_note(2, z_change, 202)],
            vec![tx_info(&sent, Some(202), false)],
        );
        let busy = Err(WalletError::NodeBusy("HTTP 429".into()));
        let out = round(&w, 202, Some(busy), Some(scanned), Some(HashSet::new()));
        assert!(matches!(w.finish_sync(out), Err(WalletError::NodeBusy(_))));
        assert!(
            w.data.pending.iter().any(|p| p.txid == sent),
            "the transparent state is a block behind"
        );
        let b = w.local_balance();
        assert_eq!(
            (b.orchard_spendable, b.orchard_pending, b.total),
            (z_change, 0, change + z_change)
        );
        let out = round(
            &w,
            202,
            Some(Ok(mined(&w, 202))),
            None,
            Some(HashSet::new()),
        );
        w.finish_sync(out).unwrap();
        assert_eq!(w.local_balance().total, change + z_change);
    }

    /// A payment that a round saw mined, and whose block a reorg then removes, is broadcast
    /// again by the next round once the node no longer has it, and its coin stays locked
    /// meanwhile: zecnerod does not take back into its mempool a transaction it has seen mined
    /// (regtest_exchange_rpc reorgs a send only before the paying wallet's next sync). Fails if
    /// the first round settles the send for good: the wallet then forgets the signed
    /// transaction, the payment is never made, and its coin is spendable again.
    #[test]
    fn a_payment_whose_block_a_reorg_removes_is_broadcast_again() {
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let mut w = regtest_wallet(dir.path());
        let own = with_coins(&mut w, 200, &[100_000_000]);
        let coin = node_utxo(&w, &own, &format!("{:064x}", 1), 100_000_000, 100);
        let coin_tx = tx_info(&coin.txid, Some(100), false);
        let p = w
            .preview_send("nmFjRjhupgdgVhG9GW8USBQyWhoJ84tLMND", 10_000_000)
            .unwrap();
        let s = w.sign_send(&p).unwrap();
        w.record_broadcast(&s, &Ok(s.txid.clone())).unwrap();
        let will_broadcast = |w: &mut Wallet| {
            w.begin_sync()
                .unwrap()
                .pending
                .iter()
                .any(|(txid, raw, _)| *txid == s.txid && *raw == s.raw_hex)
        };
        assert!(will_broadcast(&mut w));

        // Mined in block 201, which both the scan and the transparent state have.
        let change_address = p.change_address.clone().unwrap();
        let mut change = node_utxo(&w, &change_address, &s.txid, p.change, 201);
        change.output_index = 1;
        let sent = || tx_info(&s.txid, Some(201), false);
        let t = fetch(201, vec![change], vec![coin_tx.clone(), sent()]);
        let out = round(
            &w,
            201,
            Some(Ok(t)),
            Some(scan_at(&w, 201, vec![], vec![sent()])),
            Some(HashSet::new()),
        );
        w.finish_sync(out).unwrap();

        // A reorg replaces block 201: the coin is unspent again, and the payment is in no
        // block and not in the node's mempool.
        let mut st = scan_at(&w, 202, vec![], vec![]);
        st.txs.remove(&s.txid);
        let t = fetch(202, vec![coin.clone()], vec![coin_tx.clone()]);
        let out = round(&w, 202, Some(Ok(t)), Some(st), Some(HashSet::new()));
        w.finish_sync(out).unwrap();
        assert!(will_broadcast(&mut w), "the next round broadcasts it again");
        assert!(w.spendable_coins().is_empty(), "its coin stays locked");
    }

    /// A shielded payment above the money supply (21 million ZMR), or payments that add up to
    /// more, are refused before they are added to the fee, which overflows: a panic in a debug
    /// build (the exchange `serve` takes any u64 amount from its JSON-RPC) and in a release
    /// build a wrapped sum, so that the preview shows a total the transaction cannot carry.
    #[test]
    fn shielded_payments_above_the_supply_are_refused() {
        use crate::shield::{PlannedPayment, Recipient};
        use zcash_protocol::value::MAX_MONEY;
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let w = wallet_before_nu2(dir.path());
        let ua = w.unified_address().unwrap().address;
        let notes = [orchard_note(1, 100_000_000, 100)];
        let pay = |amounts: &[u64]| {
            amounts
                .iter()
                .map(|a| PlannedPayment {
                    recipient: Recipient::Orchard {
                        address: ua.clone(),
                        memo_hex: String::new(),
                    },
                    amount: *a,
                })
                .collect::<Vec<_>>()
        };
        for amounts in [
            vec![u64::MAX / 2 + 1, u64::MAX / 2 + 1],
            vec![u64::MAX],
            vec![MAX_MONEY + 1],
        ] {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                w.select_shielded_payments(&[], &[], &notes, &[], pay(&amounts))
            }));
            assert!(
                matches!(r, Ok(Err(WalletError::InvalidAmount(_)))),
                "{amounts:?}: {:?}",
                r.map(|p| p.map(|p| p.paid()))
            );
        }
        crate::params::set_regtest_nu1_height(None);
        crate::params::set_regtest_nu2_height(None);
    }
}

#[cfg(test)]
mod coin_tests {
    use super::*;
    use crate::params::ZcashCoin;
    use crate::rpc::RpcConfig;
    fn offline(net: Network) -> RpcConfig {
        let mut rpc = RpcConfig::default_for(net);
        // Unreachable: no test may talk to whatever is listening on the default RPC port.
        rpc.url = "http://127.0.0.1:1".into();
        rpc
    }

    /// A test wallet with an explicit birthday of 1 (Wallet::create with no birthday
    /// asks the node for the tip; these tests have no node).
    fn wallet_at_one(path: &std::path::Path, net: Network) -> Wallet {
        Wallet::create_for_with_birthday(
            crate::params::ZcashCoin::Zecnero,
            path,
            "pw",
            net,
            offline(net),
            Some(1),
        )
        .unwrap()
        .0
    }

    /// ZEC is live: a ZEC wallet on Testnet creates, opens, derives ZEC keys and
    /// encodes ZEC addresses, and is refused as ZMR and vice versa.
    #[test]
    fn zec_wallet_round_trip_on_testnet() {
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("z.wallet");
        let (w, seed, _b) = Wallet::create_for_with_birthday(
            ZcashCoin::Zcash,
            &p,
            "pw",
            Network::Testnet,
            offline(Network::Testnet),
            Some(1),
        )
        .unwrap();
        assert_eq!(w.coin(), ZcashCoin::Zcash);
        assert_eq!(w.coin_name(), "Zcash");
        assert_eq!(w.network(), Network::Testnet);
        // The first address is a ZEC testnet unified address (utest1...), not a ZMR one.
        let ua = w.unified_address().unwrap().address;
        assert!(ua.starts_with("utest1"), "{ua}");
        // A ZEC testnet t-address round-trips through the wallet's parser.
        let sk = crate::keys::derive_secret(
            ZcashCoin::Zcash,
            Network::Testnet,
            &seed.to_seed()[..],
            crate::keys::Chain::External,
            0,
        )
        .unwrap();
        let t = crate::keys::address_of(ZcashCoin::Zcash, Network::Testnet, &sk);
        assert!(t.starts_with('t'), "{t}");
        assert!(w.parse_recipient(&t, None).is_ok());
        drop(w);
        // Reopens only as ZEC; a ZMR open is refused.
        assert!(matches!(
            Wallet::open_for(ZcashCoin::Zecnero, &p, "pw"),
            Err(WalletError::WrongCoin { .. })
        ));
        let again = Wallet::open_for(ZcashCoin::Zcash, &p, "pw").unwrap();
        assert_eq!(again.coin(), ZcashCoin::Zcash);
        // Same seed restores the same ZEC address.
        let q = dir.path().join("z2.wallet");
        let w2 = Wallet::restore_for(
            ZcashCoin::Zcash,
            &q,
            "pw",
            seed.phrase(),
            Network::Testnet,
            offline(Network::Testnet),
        )
        .unwrap();
        assert_eq!(w2.unified_address().unwrap().address, ua);
        // ZEC on Regtest stays refused.
        let r = dir.path().join("zr.wallet");
        assert!(matches!(
            Wallet::create_for(ZcashCoin::Zcash, &r, "pw", Network::Regtest, offline(Network::Regtest)),
            Err(WalletError::Internal(_))
        ));
        // ZMR on the same network is unaffected.
        let m = dir.path().join("m.wallet");
        let wm = wallet_at_one(&m, Network::Testnet);
        assert_eq!(wm.coin(), ZcashCoin::Zecnero);
        let mua = wm.unified_address().unwrap().address;
        assert!(mua.starts_with("nutest1"), "{mua}");
    }

    #[test]
    fn pq_receive_requires_consent_and_persists_it() {
        const ZEC: ZcashCoin = ZcashCoin::Zcash;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pq.wallet");
        let net = Network::Mainnet;
        let height = 3_685_000;
        let (mut w, _, _) = Wallet::create_for_with_birthday(ZEC, &path, "pw", net, offline(net), Some(height)).unwrap();
        assert!(!w.pq_receive_available());
        assert!(w.pq_receive_address(true).unwrap().is_none());
        assert!(crate::viewkey::decode(ZEC, net, &w.export_viewing_keys("pw").unwrap().uivk).unwrap().keys.pq_receivers.is_none());
        w.data.transparent.height = height;
        w.data.sapling.as_mut().unwrap().tip = Some(crate::sapling::ScanPoint {
            height, block_hash: "01".repeat(32),
            tree: "000000".into(), notes: vec![],
            orchard_tree: "000000".into(), orchard_notes: vec![],
            ironwood_tree: "000000".into(), ironwood_notes: vec![],
            pq_coins: None,
            pq_history: false,
        });
        assert!(!w.pq_receive_available());
        w.data.sapling.as_mut().unwrap().tip.as_mut().unwrap().pq_coins = Some(vec![]);
        assert!(w.pq_receive_available());
        assert!(w.pq_receive_address(false).unwrap().is_none());
        let address = w.pq_receive_address(true).unwrap().unwrap();
        let parsed = crate::orchard_pool::decode_unified(ZEC, net, &address).unwrap().unwrap();
        assert_eq!(parsed.pq_p2sh, w.view.pq_receivers.as_ref().and_then(|p| p.get(0)));
        assert!(parsed.orchard.is_none());
        assert!(crate::viewkey::decode(ZEC, net, &w.export_viewing_keys("pw").unwrap().uivk).unwrap().keys.pq_receivers.is_some());
        drop(w);
        let mut w = Wallet::open(&path, "pw").unwrap();
        assert_eq!(w.pq_receive_address(false).unwrap(), Some(address));
    }

    /// ZEC viewing-key import: a ZEC key creates a ZEC watch-only file, a ZMR key is refused.
    #[test]
    fn zec_import_viewing_key_uses_the_coins_prefixes() {
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("z.wallet");
        let (w, _seed, _b) = Wallet::create_for_with_birthday(
            ZcashCoin::Zcash,
            &p,
            "pw",
            Network::Testnet,
            offline(Network::Testnet),
            Some(1),
        )
        .unwrap();
        let keys = w.export_viewing_keys("pw").unwrap();
        let ufvk = keys.ufvk.unwrap();
        assert!(ufvk.starts_with("uviewtest1"), "{ufvk}");
        drop(w);
        let q = dir.path().join("zwatch.wallet");
        let wi = Wallet::import_viewing_key_for(
            ZcashCoin::Zcash,
            &q,
            "pw",
            Network::Testnet,
            offline(Network::Testnet),
            &ufvk,
            1,
        )
        .unwrap();
        assert_eq!(wi.coin(), ZcashCoin::Zcash);
        assert!(wi.export_viewing_keys("pw").unwrap().ufvk.is_some());
        // A ZEC wallet cannot import a ZMR key.
        let m = dir.path().join("m.wallet");
        let wm = wallet_at_one(&m, Network::Testnet);
        let zmr_ufvk = wm.export_viewing_keys("pw").unwrap().ufvk.unwrap();
        assert!(zmr_ufvk.starts_with("nuviewtest1"), "{zmr_ufvk}");
        let z = dir.path().join("zw2.wallet");
        assert!(matches!(
            Wallet::import_viewing_key_for(
                ZcashCoin::Zcash,
                &z,
                "pw",
                Network::Testnet,
                offline(Network::Testnet),
                &zmr_ufvk,
                1
            ),
            Err(WalletError::InvalidKey(_))
        ));
    }

    /// ZEC default wallet paths are in their own folder, never the ZMR one.
    #[test]
    fn zec_default_wallet_path_is_separate() {
        let z = default_wallet_path_for(ZcashCoin::Zcash, Network::Mainnet);
        let m = default_wallet_path_for(ZcashCoin::Zecnero, Network::Mainnet);
        assert_ne!(z, m);
        assert!(z.to_string_lossy().contains("zcash-wallet"));
        assert!(m.to_string_lossy().contains("zecnero-wallet"));
        assert_eq!(default_wallet_path(Network::Mainnet), m);
    }

    #[test]
    fn zmr_wallet_coin_is_default_and_refused_as_zec() {
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("m.wallet");
        let w = wallet_at_one(&p, Network::Regtest);
        assert_eq!(w.coin(), ZcashCoin::Zecnero);
        drop(w);
        assert!(matches!(
            Wallet::open_for(ZcashCoin::Zcash, &p, "pw"),
            Err(WalletError::WrongCoin { .. })
        ));
        let w = Wallet::open(&p, "pw").unwrap();
        assert_eq!(w.coin(), ZcashCoin::Zecnero);
    }

    #[test]
    fn zec_regtest_is_refused_at_creation() {
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("zr.wallet");
        assert!(matches!(
            Wallet::create_for(ZcashCoin::Zcash, &p, "pw", Network::Regtest, offline(Network::Regtest)),
            Err(WalletError::Internal(_))
        ));
    }

    #[test]
    fn header_coin_edit_fails_authentication() {
        let _g = crate::params::REGTEST_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.wallet");
        let w = wallet_at_one(&p, Network::Regtest);
        drop(w);
        let raw = std::fs::read_to_string(&p).unwrap();
        assert!(raw.contains("\"coin\": \"zecnero\""));
        // Flip the header coin: the AEAD AAD changes, so the file no longer opens.
        let edited = raw.replace("\"coin\": \"zecnero\"", "\"coin\": \"zcash\"");
        std::fs::write(&p, edited).unwrap();
        assert!(matches!(Wallet::open(&p, "pw"), Err(WalletError::WrongPassphrase)));
    }

    /// Swap records live in the encrypted sidecar `swaps.enc` next to the wallet
    /// file, NOT in the wallet file itself: the wallet file stays byte-identical
    /// across `record_swap`, the sidecar round-trips through the wallet
    /// passphrase, and a wrong passphrase or a missing sidecar never breaks the
    /// wallet.
    #[test]
    fn swap_records_live_in_the_sidecar_not_the_wallet_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.wallet");
        let mut w = wallet_at_one(&path, Network::Regtest);
        let wallet_before = std::fs::read(&path).unwrap();
        let sidecar = crate::swap::sidecar_path(&path);
        assert!(!sidecar.exists(), "no sidecar until a swap is recorded");

        let mk = |id: &str| crate::swap::Swap {
            id: id.to_string(),
            provider: crate::swap::SwapProviderKind::Trocador,
            from_coin: crate::swap::SwapCoin::ZecShielded,
            to_coin: crate::swap::SwapCoin::Xmr,
            amount_from: "1".into(),
            amount_to: "2".into(),
            deposit_address: "d".into(),
            payout_address: "p".into(),
            refund_address: None,
            status: "waiting".into(),
            created: 1,
            updated: 1,
        };
        w.record_swap(mk("swap-1")).unwrap();
        assert!(sidecar.exists(), "sidecar written next to the wallet");
        // The wallet file did not change: record_swap does not save it.
        assert_eq!(std::fs::read(&path).unwrap(), wallet_before);
        assert!(w.list_swaps().iter().any(|s| s.id == "swap-1"));

        // A fresh wallet from the same file sees the swap (it is in the sidecar).
        drop(w);
        let w2 = Wallet::open(&path, "pw").unwrap();
        assert_eq!(
            w2.list_swaps().iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec!["swap-1"]
        );
        drop(w2);

        // The sidecar is encrypted: not readable as plain JSON, and a wrong
        // passphrase gives an empty store rather than an error.
        let raw = std::fs::read(&sidecar).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("swap-1"));
        assert!(crate::swap::load_sidecar(&path, "wrong").swaps.is_empty());

        // A damaged sidecar is empty, not fatal: the wallet still opens.
        std::fs::write(&sidecar, b"not a wallet file").unwrap();
        let mut w3 = Wallet::open(&path, "pw").unwrap();
        assert!(w3.list_swaps().is_empty());

        // Recording over a damaged sidecar is refused and leaves the damaged file as it was.
        assert!(w3.record_swap(mk("swap-2")).is_err());
        assert_eq!(std::fs::read(&sidecar).unwrap(), b"not a wallet file");
    }
}
//! FFI surface for the Flutter wallet.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use qevranta_core::{
    format_zmr, parse_zmr, Network, NodeMode, RpcConfig, WalletService, ZcashCoin,
};

static WALLET: once_cell::sync::Lazy<Mutex<Option<WalletService>>> =
    once_cell::sync::Lazy::new(|| Mutex::new(None));

/// True while a long blocking operation (sync) has temporarily moved the
/// wallet out of the static.
static SYNCING: AtomicBool = AtomicBool::new(false);
static SYNC_RECONNECTING: AtomicBool = AtomicBool::new(false);
const SYNC_RECONNECT_DELAYS: [u64; 2] = [3, 8];

/// True while the wallet is out of the static for any operation (sync, send,
/// or shield). Node and Tor changes are refused while it is set, so an
/// operation in flight always finishes on the route it started with.
static WALLET_OUT: AtomicBool = AtomicBool::new(false);

/// A live reader over the scan atomics, cached before the wallet is moved out
/// of the static so the UI keeps updating during a long sync. The closure
/// shares the wallet's own Arc, so the numbers advance as the scan runs.
type ProgressReader = Arc<dyn Fn() -> (u32, u32) + Send + Sync>;
static LIVE_PROGRESS: once_cell::sync::Lazy<Mutex<Option<ProgressReader>>> =
    once_cell::sync::Lazy::new(|| Mutex::new(None));

/// The receive addresses, cached when the wallet is opened/created/restored, so the
/// Receive screen and Home can show them while a sync holds the wallet out of the
/// static. Address derivation is local (no node call); serving the cached value
/// keeps the screen usable instead of failing with "wallet is syncing".
static ADDR_UNIFIED: once_cell::sync::Lazy<Mutex<Option<String>>> =
    once_cell::sync::Lazy::new(|| Mutex::new(None));
static ADDR_TRANSPARENT: once_cell::sync::Lazy<Mutex<Option<String>>> =
    once_cell::sync::Lazy::new(|| Mutex::new(None));

/// The open wallet's coin ('zcash' | 'zecnero'), cached for the same reason as
/// the addresses: the Home ticker and the Swap screen ask for it while a sync
/// may hold the wallet out of the static ("no wallet open" would otherwise make
/// the Swap screen fall back to a ZEC assumption).
static WALLET_COIN: once_cell::sync::Lazy<Mutex<Option<String>>> =
    once_cell::sync::Lazy::new(|| Mutex::new(None));

/// The open wallet's sync-source settings, as the Settings screen reads them. Cached for the
/// same reason as the coin: a sync holds the wallet out of the static, and the Settings
/// indexer row would otherwise disappear until the sync ends.
#[derive(Clone, Copy)]
struct IndexerSnapshot {
    hosted: bool,
    on: bool,
}

static INDEXER_SNAPSHOT: once_cell::sync::Lazy<Mutex<Option<IndexerSnapshot>>> =
    once_cell::sync::Lazy::new(|| Mutex::new(None));

/// The address the user set, kept beside the snapshot so it reads the same way while out.
static INDEXER_URL: once_cell::sync::Lazy<Mutex<String>> =
    once_cell::sync::Lazy::new(|| Mutex::new(String::new()));

/// Records the open wallet's indexer settings in the caches. Called whenever a wallet becomes
/// the current one and after each settings change.
fn cache_indexer(svc: &WalletService) {
    let coin = svc.wallet.coin();
    let hosted = qevranta_core::zec::chain::default_indexer_url(coin, svc.network()).is_some();
    let on = svc.wallet.sync_source() == qevranta_core::zec::chain::SyncSource::Lightwalletd;
    *INDEXER_SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()) = Some(IndexerSnapshot { hosted, on });
    *INDEXER_URL.lock().unwrap_or_else(|e| e.into_inner()) =
        svc.wallet.sync_indexer_url().unwrap_or_default().to_string();
}

fn clear_indexer_cache() {
    *INDEXER_SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    INDEXER_URL.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// The swap coin key for a wallet coin ('zcash' -> zec_shielded, anything else
/// -> zmr). One place so the coin mapping cannot drift between the FFI calls.
fn swap_key_for_wallet_coin(coin: &str) -> &'static str {
    if coin == "zcash" {
        "zec_shielded"
    } else {
        "zmr"
    }
}

/// Fills the address cache from the open wallet. Called whenever a wallet becomes
/// the current one (open/create/restore). Failures (e.g. a watch-only wallet with
/// no Orchard key) leave the slot empty.
fn cache_addresses(svc: &WalletService) {
    *ADDR_UNIFIED.lock().unwrap_or_else(|e| e.into_inner()) = svc.wallet.unified_address().ok().map(|a| a.address);
    // `current_addresses` is read-only (never derives or saves); its first value is the
    // transparent receive address.
    *ADDR_TRANSPARENT.lock().unwrap_or_else(|e| e.into_inner()) = svc
        .wallet
        .current_addresses()
        .ok()
        .map(|(t, _)| t.address);
    *WALLET_COIN.lock().unwrap_or_else(|e| e.into_inner()) = Some(svc.wallet.coin().to_string());
    cache_indexer(svc);
}

fn clear_address_cache() {
    *ADDR_UNIFIED.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *ADDR_TRANSPARENT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *WALLET_COIN.lock().unwrap_or_else(|e| e.into_inner()) = None;
    clear_indexer_cache();
}

/// Mainnet's default node: the Qevranta mainnet onion on the VPS (gateway on
/// 127.0.0.1:9091, forwarded by Tor). An onion address, so it works only with
/// Tor routing - which the wallet refuses to turn off for onions anyway.
const MAINNET_DEFAULT_NODE: Option<&str> =
    Some("http://cjyw4wz3azc7iuif4z6xnatcnxz2ukgj7patjqhxfx2g3rwchabumgad.onion:9091");

/// The Zcash (ZEC) mainnet default node: the Qevranta Zcash JSON-RPC onion on
/// the VPS (Zebra's RPC, loopback 127.0.0.1:8232, forwarded by Tor on the same
/// port). Like the Zecnero onion it works only through Tor, so it is refused
/// with Tor off. The node runs with cookie auth disabled, so the wallet sends
/// no credentials.
const ZEC_MAINNET_DEFAULT_NODE: Option<&str> =
    Some("http://fb4e45bs2eawywcxj34cgoq5tpoeemfrhjxo74wymurfjdv3ypimbtid.onion:8232");

/// The Zecnero (ZMR) testnet default node: the Qevranta ZMR testnet onion on
/// the VPS (gateway on 127.0.0.1:9090, forwarded by Tor). Like the mainnet
/// onions it works only through Tor, so it is refused with Tor off.
const ZECNERO_TESTNET_DEFAULT_NODE: Option<&str> =
    Some("http://j3eh5yi4peikp52sidgmpd5ci625mhbeucd5gedyrb6wkysmlvhy6cqd.onion:9090");

#[derive(Clone)]
pub struct NodeSelection {
    pub url: Option<String>, // None = default public node for the network
    pub use_tor: bool,
}

static NODE_SELECTION: once_cell::sync::Lazy<Mutex<NodeSelection>> =
    once_cell::sync::Lazy::new(|| Mutex::new(NodeSelection { url: None, use_tor: true }));

pub struct WalletBalance {
    /// Confirmed shielded funds not locked by a pending send, plus Sapling before NU2 on the
    /// Testnet. What a send can use now: Orchard + Ironwood + Sapling.
    pub spendable: String,
    /// Confirmed Ironwood notes (ZIP 258): passed for display beside the other pools.
    /// Not part of `spendable`? yes: it is.
    pub ironwood: String,
    /// Confirmed Orchard notes (spend-only from Nu6.3).
    pub orchard: String,
    /// Confirmed Sapling notes.
    pub sapling: String,
    /// Change from our own unconfirmed sends.
    pub pending: String,
    /// Mined coins that are not yet mature (under 100 confirmations).
    pub maturing: String,
    /// Mature transparent coins that must be shielded before they can be spent.
    pub shieldable: String,
    /// Sapling funds that can no longer be spent (the Testnet after NU2).
    pub sapling_frozen: String,
    /// Confirmed PQ transparent receipts, not spendable in the app.
    pub pq_received: String,
    pub tip_height: u32,
}

pub struct ScanProgress { pub scanned: u32, pub target: u32 }

pub struct SyncState {
    pub birthday: u32,
    pub scanned_height: Option<u32>,
    pub transparent_height: u32,
    pub node_tip: Option<u32>,
    pub caught_up: bool,
    pub progress_pct: u32,
}

pub struct TxHistoryEntry {
    pub txid: String,
    pub height: Option<u32>,
    pub confirmations: u32,
    pub time: Option<i64>,
    pub net: String,
    pub fee: Option<String>,
    pub is_coinbase: bool,
    pub shielded: bool,
    pub orchard: bool,
    pub memos: Vec<String>,
}

/// A payment still in the mempool (see `Wallet::pending_incoming`): shown as unconfirmed and
/// never added to the balance, the history or a saved state.
pub struct PendingIncomingView {
    pub txid: String,
    pub pool: String,
    pub amount: String,
    /// The address that was paid; empty when it cannot be written for this coin.
    pub address: String,
    pub memo: Option<String>,
}

pub struct ShownTransactionView {
    pub txid: String,
    /// `None` while unmined.
    pub height: Option<u32>,
    pub size: u64,
    pub incoming: Vec<PendingIncomingView>,
}

pub struct SendFeePreview {
    pub id: String,
    pub to: String,
    pub amount: String,
    pub fee: String,
    pub inputs: u32,
    pub is_sweep: bool,
    /// The largest amount that can be sent to `to` right now: spendable minus
    /// the fee of a transaction that spends the whole balance (a sweep). The
    /// Send-Max button fills this, so the amount shown is the amount that will
    /// actually arrive. Set by `wallet_preview_send_max`; empty otherwise.
    pub max_amount: String,
}

/// The result of a broadcast (`wallet_send`). `outcome` is one of:
///  - "sent": the node accepted the transaction; `txid` is its id.
///  - "unknown": the connection failed in a way that leaves it UNKNOWN whether
///    the node accepted the transaction. Do NOT retry (a retry can pay twice):
///    the wallet keeps it for rebroadcast and a sync settles it; check History.
pub struct SendOutcome {
    pub txid: String,
    pub outcome: String,
}

pub struct ExportBundle {
    pub unified_address: String,
    pub viewing_key: String,
}

/// What a new wallet comes back with: its recovery seed (shown once) and the
/// birthday height it was stored with (the node tip rounded back to the
/// nearest 1000). The birthday is also what the Create screen shows on the
/// seed page, so the user can see where the scan will start.
pub struct CreatedWallet {
    pub words: String,
    pub birthday: u32,
}

fn parse_network(s: &str) -> Result<Network, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "testnet" => Ok(Network::Testnet),
        "mainnet" => Ok(Network::Mainnet),
        "regtest" => Ok(Network::Regtest),
        other => Err(format!("unknown network: {other}")),
    }
}

/// The coin a wallet is for, from the string the UI passes (`zcash`/`zec`
/// for ZEC, `zecnero`/`zmr` otherwise).
fn parse_coin(s: &str) -> Result<ZcashCoin, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "zcash" | "zec" => Ok(ZcashCoin::Zcash),
        "zecnero" | "zmr" => Ok(ZcashCoin::Zecnero),
        other => Err(format!("unknown coin: {other}")),
    }
}

/// True when the URL's host name ends in `.onion` exactly. A substring test would
/// accept `example.onion.example.com`, a clearnet host that a direct connection reaches.
fn is_onion_host(url: &str) -> bool {
    let rest = match url.split_once("://") {
        Some((_, r)) => r,
        None => url,
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let host = host_port.split(':').next().unwrap_or("");
    host.to_ascii_lowercase().ends_with(".onion")
}

/// A .onion node is reachable only through Tor. With Tor off it is refused, so
/// the wallet never tries a route that cannot work.
fn refuse_onion_without_tor(url: &str, use_tor: bool) -> Result<(), String> {
    if !use_tor && is_onion_host(url) {
        return Err(
            "This node is a .onion address and only works through Tor. Turn Tor on first."
                .into(),
        );
    }
    Ok(())
}

/// A config that can never connect. Used when the chosen selection cannot be
/// built, so the wallet fails closed instead of keeping an older route.
fn dead_config() -> RpcConfig {
    RpcConfig {
        url: "http://127.0.0.1:1".to_string(),
        cookie_path: None,
        timeout_secs: 5,
        mode: NodeMode::Custom,
        socks_proxy_url: Some("socks5://127.0.0.1:1".to_string()),
    }
}

/// Request timeout by destination: onion rendezvous can far exceed a normal
/// RPC call, so onion nodes get more time than Tor's CONNECT_TIMEOUT (120s)
/// to allow slow circuits to complete before ureq gives up. Matches the
/// timeout_secs field type in RpcConfig.
fn timeout_for(url: &str) -> u64 {
    if is_onion_host(url) { 120 } else { 30 }
}

fn build_rpc(
    url: Option<&String>,
    use_tor: bool,
    network: &Network,
    coin: ZcashCoin,
) -> Result<RpcConfig, String> {
    let cfg = match url {
        Some(u) => {
            let trimmed = u.trim().trim_end_matches('/').to_string();
            RpcConfig {
                url: trimmed.clone(),
                cookie_path: None,
                timeout_secs: timeout_for(&trimmed),
                mode: NodeMode::Custom,
                socks_proxy_url: if use_tor { crate::tor_proxy::tor_proxy() } else { None },
            }
        }
        None => {
            // Per (coin, network) default onion. ZMR: mainnet + testnet onions
            // on the VPS. ZEC: the mainnet Zebra onion; ZEC testnet has no
            // Qevranta onion yet, so it keeps the upstream public testnet node.
            let default_onion = match (coin, network) {
                (ZcashCoin::Zecnero, Network::Mainnet) => MAINNET_DEFAULT_NODE,
                (ZcashCoin::Zecnero, Network::Testnet) => ZECNERO_TESTNET_DEFAULT_NODE,
                (ZcashCoin::Zcash, Network::Mainnet) => ZEC_MAINNET_DEFAULT_NODE,
                _ => None,
            };
            let mut c = match default_onion {
                Some(onion) => RpcConfig {
                    url: onion.to_string(),
                    cookie_path: None,
                    timeout_secs: timeout_for(onion),
                    mode: NodeMode::Custom,
                    socks_proxy_url: None,
                },
                // No Qevranta onion for this pair: use the upstream public node.
                // (Currently only ZEC testnet.) Anything that does have an
                // onion uses it above, so we never silently fall back to a
                // public node that would leak the wallet's IP.
                None => RpcConfig::public(*network).map_err(|e| e.to_string())?,
            };
            c.timeout_secs = timeout_for(&c.url);
            c.socks_proxy_url = if use_tor { crate::tor_proxy::tor_proxy() } else { None };
            c
        }
    };
    refuse_onion_without_tor(&cfg.url, use_tor)?;
    cfg.validate().map_err(|e| e.to_string())?;
    Ok(cfg)
}

fn server_for(network: &Network, coin: ZcashCoin) -> Result<RpcConfig, String> {
    let sel = NODE_SELECTION.lock().unwrap_or_else(|e| e.into_inner()).clone();
    // The saved selection is one global value, so it can name a built-in node of the
    // other coin (a ZEC node selected while a ZMR wallet is made). That node is never
    // used for this coin: fall back to this coin's default node instead.
    let url = match sel.url {
        Some(u) if is_other_coin_default(&u, network, coin) => None,
        other => other,
    };
    build_rpc(url.as_ref(), sel.use_tor, network, coin)
}

/// True when `url` is the built-in default node of a different coin or network.
fn is_other_coin_default(url: &str, network: &Network, coin: ZcashCoin) -> bool {
    let net = match network {
        Network::Mainnet => "mainnet",
        Network::Testnet => "testnet",
        Network::Regtest => "regtest",
    };
    let coin = coin.to_string();
    default_nodes()
        .iter()
        .any(|d| d.url == url && !(d.network == net && d.coin == coin))
}

/// Applies the current node selection to a wallet. If the selection cannot be
/// built, the wallet gets a dead route instead of an older one.
fn apply_selection(svc: &mut WalletService) -> Result<(), String> {
    let cfg = server_for(&svc.network(), svc.wallet.coin())?;
    svc.wallet
        .set_rpc_config(cfg)
        .map_err(|e| format!("set_rpc_config: {e}"))
}

/// Points the wallet at the current Tor route. Fails with the real reason if
/// Tor is not connected, so a stale or dead route is never used.
fn ensure_route(svc: &mut WalletService) -> Result<(), String> {
    let sel = NODE_SELECTION.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if sel.use_tor {
        crate::tor_embedded_abi::require_connected()?;
    }
    let cfg = build_rpc(sel.url.as_ref(), sel.use_tor, &svc.network(), svc.wallet.coin())?;
    svc.wallet
        .set_rpc_config(cfg)
        .map_err(|e| format!("set_rpc_config: {e}"))
}

/// Takes the wallet out of the static for a long operation.
fn take_wallet() -> Option<WalletService> {
    let taken = lock_wallet().take();
    if taken.is_some() {
        WALLET_OUT.store(true, Ordering::SeqCst);
    }
    taken
}

/// Puts a wallet taken for a long operation back, with the node selection the
/// user has chosen since it was taken. Falls back to a dead route on failure,
/// since it cannot return an error to the caller.
fn put_back(mut svc: WalletService) {
    // Every put-back rebuilds the route from the current selection and the live Tor port
    // (tor_proxy() reads the port and credentials each time), so a Tor restart since the
    // operation began is picked up here.
    if apply_selection(&mut svc).is_err() {
        let _ = svc.wallet.set_rpc_config(dead_config());
    }
    *lock_wallet() = Some(svc);
    WALLET_OUT.store(false, Ordering::SeqCst);
}

/// Set the node the wallet talks to, and whether to route it through Tor.
/// Refused while the wallet is busy, and refused for an onion node with Tor off.
/// On refusal nothing changes.
pub fn set_node(url: Option<String>, use_tor: bool) -> Result<String, String> {
    if WALLET_OUT.load(Ordering::SeqCst) {
        // Re-applying the selection already in force (for example on window resume)
        // is not a change, so it is accepted. The selection is applied when the
        // current operation finishes.
        let same = {
            let cur = NODE_SELECTION.lock().unwrap_or_else(|e| e.into_inner());
            cur.url == url && cur.use_tor == use_tor
        };
        if same {
            // The route is rebuilt from the current selection when the operation finishes
            // (put_back), so it is applied then, not dropped.
            return Ok("node set (applies when the current operation finishes)".to_string());
        }
        return Err(
            "the wallet is busy with a sync or send. Try again when it finishes.".into(),
        );
    }
    if let Some(u) = &url {
        refuse_onion_without_tor(u, use_tor)?;
        let c = RpcConfig {
            url: u.trim().trim_end_matches('/').to_string(),
            cookie_path: None,
            timeout_secs: 30,
            mode: NodeMode::Custom,
            socks_proxy_url: if use_tor { crate::tor_proxy::tor_proxy() } else { None },
        };
        c.validate().map_err(|e| e.to_string())?;
    }
    let next = NodeSelection { url: url.clone(), use_tor };
    let mut guard = lock_wallet();
    if let Some(svc) = guard.as_mut() {
        // Build the new config before anything changes. If it fails, the
        // wallet and the saved selection both stay as they were.
        let net = svc.network();
        let coin = svc.wallet.coin();
        let cfg = build_rpc(next.url.as_ref(), next.use_tor, &net, coin)?;
        svc.wallet
            .set_rpc_config(cfg)
            .map_err(|e| format!("set_rpc_config: {e}"))?;
    }
    *NODE_SELECTION.lock().unwrap_or_else(|e| e.into_inner()) = next;
    Ok("node set".to_string())
}

/// Where the wallet's Sapling scan reads blocks from: `true` for the Qevranta indexer
/// (Zecnero Mainnet only, experimental), `false` for the node. Refused while the wallet is
/// busy with a sync or send. On refusal nothing changes.
pub async fn set_sync_indexer(indexer: bool) -> Result<String, String> {
    if WALLET_OUT.load(Ordering::SeqCst) {
        return Err(
            "the wallet is busy with a sync or send. Try again when it finishes.".into(),
        );
    }
    let source = if indexer {
        qevranta_core::zec::chain::SyncSource::Lightwalletd
    } else {
        qevranta_core::zec::chain::SyncSource::FullNode
    };
    // Turning the indexer on reads the node's tip over the network, which can take
    // up to the onion timeout. The wallet is taken out of the lock for that call, so
    // other FFI calls are not held up behind it.
    ensure_not_busy()?;
    let mut svc = take_wallet().ok_or_else(closed_wallet_err)?;
    // The indexer's network calls block, so they run off the async worker threads.
    let joined = tokio::task::spawn_blocking(move || {
        let res = svc
            .wallet
            .set_sync_source(source)
            .map_err(|e| format!("set_sync_source: {e}"));
        (res, svc)
    })
    .await;
    let (result, svc_back) = match joined {
        Ok(v) => v,
        Err(e) => {
            WALLET_OUT.store(false, Ordering::SeqCst);
            return Err(format!("indexer thread failed; wallet left closed to protect state: {e}"));
        }
    };
    put_back(svc_back);
    result?;
    if let Some(svc) = lock_wallet().as_ref() {
        cache_indexer(svc);
    }
    Ok("sync source set".to_string())
}

/// The user's own indexer address for the Lightwalletd source (`.onion` only, http://host:port),
/// or an empty string for the hosted one. Refused while the wallet is busy; the address is
/// checked before anything changes, and the saved file is only changed when the check passes.
pub fn set_sync_indexer_url(url: String) -> Result<String, String> {
    if WALLET_OUT.load(Ordering::SeqCst) {
        return Err(
            "the wallet is busy with a sync or send. Try again when it finishes.".into(),
        );
    }
    let mut guard = lock_wallet();
    let svc = guard.as_mut().ok_or_else(|| "no wallet is open".to_string())?;
    let value = if url.trim().is_empty() {
        None
    } else {
        Some(url.as_str())
    };
    svc.wallet
        .set_sync_indexer_url(value)
        .map_err(|e| format!("set_sync_indexer_url: {e}"))?;
    cache_indexer(svc);
    Ok("indexer address set".to_string())
}

pub fn init_tor() -> Result<String, String> {
    crate::tor_embedded_abi::init()?;
    Ok("started".to_string())
}

pub fn tor_phase() -> String {
    crate::tor_embedded_abi::phase()
}

pub fn stop_tor() -> String {
    crate::tor_embedded_abi::stop();
    "stopped".to_string()
}

pub fn wallet_close() -> String {
    // Refuse while a long operation holds the wallet OUT of the static: a
    // close now would be undone when put_back() resurrects the wallet.
    if SYNCING.load(Ordering::SeqCst) || WALLET_OUT.load(Ordering::SeqCst) {
        return "busy".to_string();
    }
    *lock_wallet() = None;
    clear_address_cache();
    *VERIFY_ATTEMPTS.lock().unwrap_or_else(|e| e.into_inner()) = (0, None);
    "closed".to_string()
}

/// The network of the open wallet, for filtering the node directory in
/// Settings. Local only: no node call, and the wallet is only borrowed.
pub fn wallet_network() -> Result<String, String> {
    let guard = lock_wallet();
    let svc = guard.as_ref().ok_or_else(closed_wallet_err)?;
    Ok(match svc.network() {
        Network::Mainnet => "mainnet".to_string(),
        Network::Testnet => "testnet".to_string(),
        Network::Regtest => "regtest".to_string(),
    })
}

/// True while a long operation (sync/send/shield) has the wallet out of the
/// static. The Receive screen uses this to label a cached address as the
/// current one instead of claiming it is freshly generated.
pub fn wallet_is_syncing() -> bool {
    SYNCING.load(Ordering::SeqCst)
}

/// Whether the open wallet's coin and network have a hosted indexer. False with no wallet open.
pub fn sync_indexer_hosted() -> bool {
    indexer_snapshot().map_or(false, |s| s.hosted)
}

/// The cached snapshot, so Settings still sees the wallet while a sync holds it out.
fn indexer_snapshot() -> Option<IndexerSnapshot> {
    INDEXER_SNAPSHOT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|s| IndexerSnapshot { hosted: s.hosted, on: s.on })
}

/// Whether the open wallet syncs from the indexer. False while a sync or send holds the
/// wallet out, or with no wallet open.
pub fn sync_indexer_on() -> bool {
    indexer_snapshot().map_or(false, |s| s.on)
}

/// The user's own indexer address, or an empty string for the hosted one. Local only.
pub fn sync_indexer_url() -> String {
    INDEXER_URL.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Locks the wallet static. A panic on another thread while it held the lock leaves
/// the mutex poisoned; the state it guards is still valid, so recover it instead of
/// panicking on every later call (which would stop the app until restart).
fn lock_wallet() -> std::sync::MutexGuard<'static, Option<WalletService>> {
    WALLET.lock().unwrap_or_else(|e| e.into_inner())
}

/// The error for a call that finds no wallet in the static. While an operation holds the
/// wallet out, that is busy, not closed, so say so.
fn closed_wallet_err() -> String {
    if SYNCING.load(Ordering::SeqCst) || WALLET_OUT.load(Ordering::SeqCst) {
        "the wallet is busy with a sync or send. Try again when it finishes.".into()
    } else {
        "no wallet open".into()
    }
}

/// Refuse a call while another operation holds the wallet out of the static.
/// A clear "busy" message rather than a misleading "no wallet open".
fn ensure_not_busy() -> Result<(), String> {
    if SYNCING.load(Ordering::SeqCst) || WALLET_OUT.load(Ordering::SeqCst) {
        return Err("the wallet is busy with a sync or send. Try again when it finishes.".into());
    }
    Ok(())
}

/// The coin of the open wallet ('zecnero' | 'zcash'), read from the wallet's
/// own authenticated header. Local only: no node call, wallet borrowed. While a
/// sync holds the wallet out of the static, the cached coin is served instead.
pub fn wallet_coin() -> Result<String, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return WALLET_COIN
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| "wallet is syncing - wait for it to finish".into());
    }
    let guard = lock_wallet();
    let svc = guard.as_ref().ok_or_else(closed_wallet_err)?;
    Ok(svc.wallet.coin().to_string())
}

/// One built-in node: the single source the Dart node directory reads, so the
/// onion addresses live only in the constants above.
pub struct DefaultNode {
    pub network: String,
    pub coin: String,
    pub url: String,
}

/// The built-in onion nodes (ZMR mainnet and testnet, ZEC mainnet). Pure
/// constants: no wallet, no node call.
pub fn default_nodes() -> Vec<DefaultNode> {
    [
        ("mainnet", "zecnero", MAINNET_DEFAULT_NODE),
        ("testnet", "zecnero", ZECNERO_TESTNET_DEFAULT_NODE),
        ("mainnet", "zcash", ZEC_MAINNET_DEFAULT_NODE),
    ]
    .into_iter()
    .filter_map(|(network, coin, url)| {
        url.map(|u| DefaultNode {
            network: network.to_string(),
            coin: coin.to_string(),
            url: u.to_string(),
        })
    })
    .collect()
}

#[flutter_rust_bridge::frb(init)]
pub fn init_app() {
    flutter_rust_bridge::setup_default_user_utils();
}

pub async fn wallet_create(
    path: String,
    passphrase: String,
    network: String,
    coin: Option<String>,
) -> Result<CreatedWallet, String> {
    // Refuse while another wallet is mid-operation: inserting a new wallet
    // now means put_back() would clobber it with the old one on return.
    if SYNCING.load(Ordering::SeqCst) || WALLET_OUT.load(Ordering::SeqCst) {
        return Err("the wallet is busy with a sync or send. Try again when it finishes.".into());
    }
    *lock_wallet() = None;
    clear_address_cache();
    let net = parse_network(&network)?;
    let coin = parse_coin(coin.as_deref().unwrap_or("zecnero"))?;
    let rpc = server_for(&net, coin)?;
    let path_p = std::path::PathBuf::from(path);
    let (svc, seed, birthday) = tokio::task::spawn_blocking(move || {
        WalletService::create_for_with_birthday(coin, &path_p, &passphrase, net, rpc, None)
    })
    .await
    .map_err(|e| format!("join error: {e}"))?
    .map_err(|e| e.to_string())?;
    let words = seed.phrase().to_string();
    cache_addresses(&svc);
    *lock_wallet() = Some(svc);
    Ok(CreatedWallet {
        words,
        birthday,
    })
}

/// The node's current block height (its tip) for `coin` on `network`, so the
/// Create wallet screen can show the birthday a new wallet would get before it
/// is created (it rounds the tip back to the nearest 1000 itself).
///
/// No wallet needs to be open: this probes the node that a wallet of this
/// coin/network would use. Uses the same node/Tor route as everything else
/// (through the selected node or the per-coin default onion), with a short
/// timeout so an unreachable node fails fast rather than stalling the UI.
pub async fn wallet_node_tip(coin: Option<String>, network: String) -> Result<u32, String> {
    if SYNCING.load(Ordering::SeqCst) || WALLET_OUT.load(Ordering::SeqCst) {
        return Err("the wallet is busy with a sync or send. Try again when it finishes.".into());
    }
    let net = parse_network(&network)?;
    let coin = parse_coin(coin.as_deref().unwrap_or("zecnero"))?;
    let rpc = server_for(&net, coin)?;
    tokio::task::spawn_blocking(move || {
        let mut rpc = rpc;
        rpc.timeout_secs = rpc.timeout_secs.min(10);
        qevranta_core::zec::rpc::Rpc::new(rpc)
            .map_err(|e| e.to_string())?
            .block_count()
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("join error: {e}"))?
}

pub async fn wallet_restore(
    path: String,
    passphrase: String,
    words: String,
    network: String,
    birthday: Option<u32>,
    coin: Option<String>,
) -> Result<String, String> {
    // Refuse while another wallet is mid-operation (same guard as create).
    if SYNCING.load(Ordering::SeqCst) || WALLET_OUT.load(Ordering::SeqCst) {
        return Err("the wallet is busy with a sync or send. Try again when it finishes.".into());
    }
    *lock_wallet() = None;
    clear_address_cache();
    let net = parse_network(&network)?;
    let coin = parse_coin(coin.as_deref().unwrap_or("zecnero"))?;
    let rpc = server_for(&net, coin)?;
    let path_p = std::path::PathBuf::from(path);
    let svc = tokio::task::spawn_blocking(move || {
        WalletService::restore_for(coin, &path_p, &passphrase, &words, net, rpc, birthday)
    })
    .await
    .map_err(|e| format!("join error: {e}"))?
    .map_err(|e| e.to_string())?;
    cache_addresses(&svc);
    *lock_wallet() = Some(svc);
    Ok("restored".to_string())
}

pub async fn wallet_open(path: String, passphrase: String) -> Result<String, String> {
    // Refuse while another wallet is mid-operation: opening B while A syncs
    // would let A's put_back() clobber B with A's keys -- the wrong wallet
    // served under the new wallet's name. Refusal is fail-closed and retriable.
    if SYNCING.load(Ordering::SeqCst) || WALLET_OUT.load(Ordering::SeqCst) {
        return Err("the wallet is busy with a sync or send. Try again when it finishes.".into());
    }
    *lock_wallet() = None;
    clear_address_cache();
    let path_p = std::path::PathBuf::from(path);
    let mut svc = tokio::task::spawn_blocking(move || WalletService::open(&path_p, &passphrase))
        .await.map_err(|e| format!("join error: {e}"))?.map_err(|e| e.to_string())?;
    // Apply the current selection BEFORE the wallet becomes visible, so no call
    // can run on the route saved in the wallet file. Configuration errors are
    // surfaced: the user sees why the wallet cannot be used online. Tor does
    // NOT need to be connected here - offline features (balance, history)
    // still work, and the killswitch blocks network operations until it is.
    apply_selection(&mut svc)?;
    cache_addresses(&svc);
    *lock_wallet() = Some(svc);
    Ok("opened".to_string())
}

pub async fn wallet_unified_address() -> Result<String, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return ADDR_UNIFIED
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| "wallet is syncing - wait for it to finish".into());
    }
    let mut guard = lock_wallet();
    let svc = guard.as_mut().ok_or_else(closed_wallet_err)?;
    let a = svc.unified_address().map_err(|e| e.to_string())?.address;
    *ADDR_UNIFIED.lock().unwrap_or_else(|e| e.into_inner()) = Some(a.clone());
    Ok(a)
}

/// Fresh unified receive address via the wallet's deposit-address path: a new
/// shielded address for one payment. Orchard and (where the network has
/// Sapling) Sapling receivers, NEVER a transparent one. Local, no node call.
pub async fn wallet_receive_address() -> Result<String, String> {
    if SYNCING.load(Ordering::SeqCst) {
        // The shielded receive address is local; serve the cached current one so
        // the Receive screen works while a scan runs. A genuinely fresh address
        // needs the wallet, so the UI checks `wallet_is_syncing` and labels the
        // cached address as the current one instead of claiming it is new.
        return ADDR_UNIFIED
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| "wallet is syncing - wait for it to finish".into());
    }
    let mut guard = lock_wallet();
    let svc = guard.as_mut().ok_or_else(closed_wallet_err)?;
    let a = svc
        .wallet
        .new_deposit_address(
            qevranta_core::zec::exchange::DepositAddressKind::Unified,
            None,
        )
        .map_err(|e| e.to_string())?;
    *ADDR_UNIFIED.lock().unwrap_or_else(|e| e.into_inner()) = Some(a.address.clone());
    Ok(a.address)
}

/// Whether the local scan state is ready for PQ receipt testing.
pub async fn wallet_pq_receive_available() -> bool {
    !SYNCING.load(Ordering::SeqCst)
        && lock_wallet().as_ref().is_some_and(|svc| {
            svc.network() == Network::Testnet && svc.wallet.pq_receive_available()
        })
}

/// Issue the stable ZEC PQ address after the user accepts publicly linked payments.
pub async fn wallet_pq_receive_address(accept_reuse: bool) -> Result<Option<String>, String> {
    ensure_not_busy()?;
    let mut guard = lock_wallet();
    let svc = guard.as_mut().ok_or_else(closed_wallet_err)?;
    if svc.network() != Network::Testnet {
        return Ok(None);
    }
    svc.wallet.pq_receive_address(accept_reuse).map_err(|e| e.to_string())
}

/// The wallet's transparent (P2PKH) receive address: what a mining pool pays
/// its block rewards to. Derived from the wallet key, no node call, and the
/// address does not change until it has been used. This is NOT a payment
/// address - mined coins only; for the coins that have a mining pool (ZMR).
pub async fn wallet_mining_address() -> Result<String, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return ADDR_TRANSPARENT
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| "wallet is syncing - wait for it to finish".into());
    }
    let mut guard = lock_wallet();
    let svc = guard.as_mut().ok_or_else(closed_wallet_err)?;
    let a = svc
        .wallet
        .receive_address()
        .map_err(|e| e.to_string())?;
    *ADDR_TRANSPARENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(a.address.clone());
    Ok(a.address)
}

/// Exports the unified address + VIEWING key only (uivk). Upstream zecnero-wallet
/// exposes no spend-key export (only export_viewing_keys at wallet.rs:588), so
/// spend authority cannot leave the wallet through this API. Passphrase is
/// re-confirmed against the wallet KDF on the Rust side; wrong passphrase fails
/// closed. Present as high-consequence in the UI.
///
/// KDF note: export_viewing_keys re-runs the wallet KDF (Argon2id -- slow by
/// design), so it runs on spawn_blocking like wallet_open: an inline call would
/// stall the shared async executor that serves every other FFI call.
pub async fn wallet_export_bundle(passphrase: String) -> Result<ExportBundle, String> {
    ensure_not_busy()?;
    let svc = match take_wallet() {
        Some(s) => s,
        None => return Err(closed_wallet_err()),
    };
    let joined = tokio::task::spawn_blocking(move || {
        let res = (|| -> Result<ExportBundle, String> {
            let addr = svc
                .unified_address()
                .map_err(|e| e.to_string())?
                .address;
            let keys = svc
                .wallet
                .export_viewing_keys(&passphrase)
                .map_err(|e| e.to_string())?;
            Ok(ExportBundle {
                unified_address: addr,
                viewing_key: keys.uivk,
            })
        })();
        (res, svc)
    })
    .await;
    match joined {
        Ok((res, svc_back)) => {
            put_back(svc_back);
            res
        }
        Err(e) => {
            WALLET_OUT.store(false, Ordering::SeqCst);
            Err(format!("export thread failed: {e}"))
        }
    }
}

/// Transaction history from local wallet state (no network call).
pub async fn wallet_history(limit: u32) -> Result<Vec<TxHistoryEntry>, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return Err("wallet is syncing - wait for it to finish".into());
    }
    let mut guard = lock_wallet();
    let svc = guard.as_mut().ok_or_else(closed_wallet_err)?;
    let entries = svc.history(limit as usize).map_err(|e| e.to_string())?;
    Ok(entries
        .into_iter()
        .map(|e| {
            let net = if e.net >= 0 {
                format_zmr(e.net as u64)
            } else {
                format!("-{}", format_zmr((-e.net as i128) as u64))
            };
            TxHistoryEntry {
                txid: e.txid,
                height: e.height,
                confirmations: e.confirmations,
                time: e.time,
                net,
                fee: e.fee.map(format_zmr),
                is_coinbase: e.is_coinbase,
                shielded: e.shielded,
                orchard: e.orchard,
                memos: e.memos,
            }
        })
        .collect())
}

/// Fee + input preview for the confirm dialog, WITHOUT broadcasting. Takes
/// the wallet out for the blocking work (like `wallet_send`), so the shared
/// wallet mutex is never held across the await and other calls keep serving.
pub async fn wallet_preview_send(
    to: String,
    amount: String,
    memo: Option<String>,
) -> Result<SendFeePreview, String> {
    preview_send_impl(to, amount, memo, false).await
}

/// Explicit opt-in to experimental Zcash testnet PQ inputs. No memo or sweep.
pub async fn wallet_preview_send_pq(to: String, amount: String) -> Result<SendFeePreview, String> {
    preview_send_impl(to, amount, None, true).await
}

async fn preview_send_impl(
    to: String,
    amount: String,
    memo: Option<String>,
    pq: bool,
) -> Result<SendFeePreview, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return Err("wallet is syncing - wait for it to finish".into());
    }
    let amount = parse_zmr(&amount).map_err(|e| e.to_string())?;
    let mut svc = take_wallet().ok_or_else(closed_wallet_err)?;
    if let Err(e) = ensure_route(&mut svc) {
        put_back(svc);
        return Err(e);
    }
    let joined = tokio::task::spawn_blocking(move || {
        let res = if pq {
            svc.wallet.preview_send_pq(&to, amount)
        } else {
            svc.preview_send_shielded(&to, amount, memo.as_deref())
        };
        (res, svc)
    })
    .await;
    match joined {
        Ok((res, svc_back)) => {
            put_back(svc_back);
            let p = res.map_err(|e| crate::tor_proxy::redact(&e.to_string()))?;
            Ok(SendFeePreview {
                id: p.id,
                to: p.to,
                amount: format_zmr(p.amount),
                fee: format_zmr(p.fee),
                inputs: p.inputs,
                is_sweep: p.is_sweep,
                max_amount: String::new(),
            })
        }
        Err(e) => {
            WALLET_OUT.store(false, Ordering::SeqCst);
            Err(format!("preview thread failed: {e}"))
        }
    }
}

/// A preview of the LARGEST amount that can be sent to `to` right now: the
/// spendable balance minus the fee of a transaction that spends it all. The
/// Send-Max button calls this and fills `amount` from the returned preview.
/// Returns the same shape as `wallet_preview_send`, with `max_amount` set.
pub async fn wallet_preview_send_max(
    to: String,
    memo: Option<String>,
) -> Result<SendFeePreview, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return Err("wallet is syncing - wait for it to finish".into());
    }
    let mut svc = take_wallet().ok_or_else(closed_wallet_err)?;
    if let Err(e) = ensure_route(&mut svc) {
        put_back(svc);
        return Err(e);
    }
    let joined = tokio::task::spawn_blocking(move || {
        let res = svc.preview_send_max_shielded(&to, memo.as_deref());
        (res, svc)
    })
    .await;
    match joined {
        Ok((res, svc_back)) => {
            put_back(svc_back);
            let p = res.map_err(|e| crate::tor_proxy::redact(&e.to_string()))?;
            Ok(SendFeePreview {
                id: p.id,
                to: p.to,
                amount: format_zmr(p.amount),
                fee: format_zmr(p.fee),
                inputs: p.inputs,
                is_sweep: p.is_sweep,
                max_amount: format_zmr(p.amount),
            })
        }
        Err(e) => {
            WALLET_OUT.store(false, Ordering::SeqCst);
            Err(format!("preview max thread failed: {e}"))
        }
    }
}

/// Scan progress. During a sync this reads the cached live atomics.
pub async fn wallet_scan_progress() -> Result<ScanProgress, String> {
    if SYNCING.load(Ordering::SeqCst) {
        if SYNC_RECONNECTING.load(Ordering::SeqCst) {
            return Err("sync reconnecting".into());
        }
        if let Some(r) = LIVE_PROGRESS.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            let (scanned, target) = r();
            return Ok(ScanProgress { scanned, target });
        }
        return Err("wallet is syncing".into());
    }
    let guard = lock_wallet();
    let svc = guard.as_ref().ok_or_else(closed_wallet_err)?;
    let p = svc.wallet.scan_progress();
    Ok(ScanProgress {
        scanned: p.scanned.load(Ordering::Relaxed),
        target: p.target.load(Ordering::Relaxed),
    })
}

pub async fn wallet_sync_state() -> Result<SyncState, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return Err("wallet is syncing".into());
    }
    let guard = lock_wallet();
    let svc = guard.as_ref().ok_or_else(closed_wallet_err)?;
    let s = svc.sync_state();
    let progress_pct = match (s.birthday, s.scanned_height, s.node_tip) {
        (b, Some(h), Some(tip)) if tip > b => {
            ((h.saturating_sub(b)) * 100 / (tip - b)).min(100) as u32
        }
        _ => 0,
    };
    Ok(SyncState {
        birthday: s.birthday,
        scanned_height: s.scanned_height,
        transparent_height: s.transparent_height,
        node_tip: s.node_tip,
        caught_up: s.caught_up,
        progress_pct,
    })
}

/// Reset the scan to `birthday` (or the wallet's birthday when None), so the
/// next sync re-scans from there. Local; no node call. Returns the height the
/// scan was reset to.
pub async fn wallet_rescan(birthday: Option<u32>) -> Result<String, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return Err("wallet is syncing - wait for it to finish".into());
    }
    let mut guard = lock_wallet();
    let svc = guard.as_mut().ok_or_else(closed_wallet_err)?;
    let b = svc.reset_scan(birthday).map_err(|e| e.to_string())?;
    Ok(format!("scan reset to {b}"))
}

/// The Home screen figures from a library balance. Spendable is what a send can use now
/// (Orchard, plus Sapling before NU2 on the Testnet). Pending is unconfirmed change from our
/// own sends. Maturing and shieldable are mined coins.
fn balance_view(b: &qevranta_core::Balance) -> WalletBalance {
    WalletBalance {
        spendable: format_zmr(b.orchard_spendable + b.ironwood_spendable + b.shielded_spendable),
        ironwood: format_zmr(b.ironwood_spendable),
        orchard: format_zmr(b.orchard_spendable),
        sapling: format_zmr(b.shielded_spendable),
        pending: format_zmr(
            b.pending_incoming + b.shielded_pending + b.orchard_pending + b.ironwood_pending,
        ),
        maturing: format_zmr(b.immature),
        shieldable: format_zmr(b.coinbase_shield_only + b.spendable),
        sapling_frozen: format_zmr(b.sapling_frozen),
        pq_received: format_zmr(b.pq_received),
        tip_height: b.tip_height,
    }
}

/// The balance from the last sync, without touching the node. While a sync or send holds
/// the wallet, it reports that instead.
pub fn wallet_local_balance() -> Result<WalletBalance, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return Err("wallet is syncing - wait for it to finish".into());
    }
    let guard = lock_wallet();
    let svc = guard.as_ref().ok_or_else(closed_wallet_err)?;
    Ok(balance_view(&svc.wallet.local_balance()))
}

pub async fn wallet_sync_and_balance() -> Result<WalletBalance, String> {
    if SYNCING.swap(true, Ordering::SeqCst) {
        return Err("wallet is syncing".into());
    }

    if let Some(p) = lock_wallet().as_ref().map(|s| s.wallet.scan_progress()) {
        let reader: ProgressReader = Arc::new(move || {
            (p.scanned.load(Ordering::Relaxed), p.target.load(Ordering::Relaxed))
        });
        *LIVE_PROGRESS.lock().unwrap_or_else(|e| e.into_inner()) = Some(reader);
    }

    let mut svc = match take_wallet() {
        Some(s) => s,
        None => {
            SYNCING.store(false, Ordering::SeqCst);
            *LIVE_PROGRESS.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return Err("no wallet open".into());
        }
    };
    if let Err(e) = ensure_route(&mut svc) {
        put_back(svc);
        SYNCING.store(false, Ordering::SeqCst);
        *LIVE_PROGRESS.lock().unwrap_or_else(|e| e.into_inner()) = None;
        return Err(e);
    }
    let joined = tokio::task::spawn_blocking(move || {
        let mut delays = SYNC_RECONNECT_DELAYS.into_iter();
        let res = loop {
            match svc.wallet.sync() {
                Ok(_) => break Ok(svc.wallet.local_balance()),
                Err(e) => {
                    // Only the explicit sync action retries. The next round opens a
                    // new connection and checks the saved checkpoint before continuing.
                    if !svc.wallet.rpc_config().is_proxied()
                        || !matches!(e, qevranta_core::WalletError::NodeUnreachable(_))
                    {
                        break Err(e.to_string());
                    }
                    let Some(delay) = delays.next() else {
                        break Err(e.to_string());
                    };
                    SYNC_RECONNECTING.store(true, Ordering::SeqCst);
                    std::thread::sleep(std::time::Duration::from_secs(delay));
                    let route = ensure_route(&mut svc);
                    SYNC_RECONNECTING.store(false, Ordering::SeqCst);
                    if let Err(e) = route {
                        break Err(e);
                    }
                }
            }
        };
        (res, svc)
    })
    .await;
    SYNC_RECONNECTING.store(false, Ordering::SeqCst);

    match joined {
        Ok((res, svc_back)) => {
            put_back(svc_back);
            SYNCING.store(false, Ordering::SeqCst);
            *LIVE_PROGRESS.lock().unwrap_or_else(|e| e.into_inner()) = None;
            let bal = res.map_err(|e| crate::tor_proxy::redact(&e))?;
            Ok(balance_view(&bal))
        }
        Err(e) => {
            WALLET_OUT.store(false, Ordering::SeqCst);
            SYNCING.store(false, Ordering::SeqCst);
            *LIVE_PROGRESS.lock().unwrap_or_else(|e| e.into_inner()) = None;
            Err(format!("sync thread failed; wallet left closed to protect state: {e}"))
        }
    }
}

/// What the mempool's unmined transactions pay this wallet, from the indexer.
///
/// Transient: nothing is saved and the balance keeps counting only mined notes, so this is
/// the "incoming, unconfirmed" line on Home. Empty when the wallet syncs from the node (the
/// node has no mempool stream this wallet reads), and empty while the wallet is busy.
pub async fn wallet_pending_incoming() -> Result<Vec<PendingIncomingView>, String> {
    ensure_not_busy()?;
    let mut svc = take_wallet().ok_or_else(closed_wallet_err)?;
    if let Err(e) = ensure_route(&mut svc) {
        put_back(svc);
        return Err(e);
    }
    let joined = tokio::task::spawn_blocking(move || {
        let res = svc.wallet.pending_incoming();
        (res, svc)
    })
    .await;
    let (res, svc_back) = match joined {
        Ok(v) => v,
        Err(e) => {
            WALLET_OUT.store(false, Ordering::SeqCst);
            return Err(format!("indexer thread failed; wallet left closed to protect state: {e}"));
        }
    };
    put_back(svc_back);
    let found = res.map_err(|e| crate::tor_proxy::redact(&e.to_string()))?;
    Ok(found
        .into_iter()
        .map(|p| PendingIncomingView {
            txid: p.txid,
            pool: match p.pool {
                qevranta_core::Pool::Sapling => "sapling".to_string(),
                qevranta_core::Pool::Orchard => "orchard".to_string(),
                qevranta_core::Pool::Ironwood => "ironwood".to_string(),
            },
            amount: format_zmr(p.value),
            address: p.address.unwrap_or_default(),
            memo: p.memo,
        })
        .collect())
}

/// One transaction from the indexer, for the show-transaction screen. Read-only: nothing is
/// saved. Refused unless the wallet syncs from the indexer. `txid` is display hex.
pub async fn wallet_show_transaction(txid: String) -> Result<ShownTransactionView, String> {
    ensure_not_busy()?;
    let mut svc = take_wallet().ok_or_else(closed_wallet_err)?;
    if let Err(e) = ensure_route(&mut svc) {
        put_back(svc);
        return Err(e);
    }
    let joined = tokio::task::spawn_blocking(move || {
        let res = svc.wallet.show_transaction(&txid);
        (res, svc)
    })
    .await;
    let (res, svc_back) = match joined {
        Ok(v) => v,
        Err(e) => {
            WALLET_OUT.store(false, Ordering::SeqCst);
            return Err(format!("indexer thread failed; wallet left closed to protect state: {e}"));
        }
    };
    put_back(svc_back);
    let shown = res.map_err(|e| crate::tor_proxy::redact(&e.to_string()))?;
    Ok(ShownTransactionView {
        txid: shown.txid,
        height: shown.height,
        size: shown.size as u64,
        incoming: shown
            .incoming
            .into_iter()
            .map(|p| PendingIncomingView {
                txid: p.txid,
                pool: match p.pool {
                    qevranta_core::Pool::Sapling => "sapling".to_string(),
                    qevranta_core::Pool::Orchard => "orchard".to_string(),
                    qevranta_core::Pool::Ironwood => "ironwood".to_string(),
                },
                amount: format_zmr(p.value),
                address: p.address.unwrap_or_default(),
                memo: p.memo,
            })
            .collect(),
    })
}

pub async fn wallet_send(preview_id: String) -> Result<SendOutcome, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return Err("wallet is syncing - wait for it to finish".into());
    }
    let mut svc = take_wallet().ok_or_else(closed_wallet_err)?;
    if let Err(e) = ensure_route(&mut svc) {
        put_back(svc);
        return Err(e);
    }
    let joined = tokio::task::spawn_blocking(move || {
        // The preview id identifies exactly the transaction the user approved:
        // `preview_by_id` returns a SendPreview clone, and confirm_send refuses
        // it as stale if anything changed since it was made.
        let res = svc
            .confirm_send_by_id(&preview_id)
            .map(|sent| sent.txid);
        (res, svc)
    })
    .await;
    match joined {
        Ok((res, svc_back)) => {
            put_back(svc_back);
            match res {
                Ok(txid) => Ok(SendOutcome {
                    txid,
                    outcome: "sent".into(),
                }),
                Err(qevranta_core::WalletError::BroadcastOutcomeUnknown { txid, .. }) => {
                    Ok(SendOutcome {
                        txid,
                        outcome: "unknown".into(),
                    })
                }
                Err(e) => Err(crate::tor_proxy::redact(&e.to_string())),
            }
        }
        Err(e) => {
            WALLET_OUT.store(false, Ordering::SeqCst);
            Err(format!("send thread failed: {e}"))
        }
    }
}

pub async fn wallet_shield() -> Result<String, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return Err("wallet is syncing - wait for it to finish".into());
    }
    let mut svc = take_wallet().ok_or_else(closed_wallet_err)?;
    if let Err(e) = ensure_route(&mut svc) {
        put_back(svc);
        return Err(e);
    }
    let joined = tokio::task::spawn_blocking(move || {
        let res = svc.shield().map(|sent| sent.txid);
        (res, svc)
    })
    .await;
    match joined {
        Ok((res, svc_back)) => {
            put_back(svc_back);
            res.map_err(|e| crate::tor_proxy::redact(&e.to_string()))
        }
        Err(e) => {
            WALLET_OUT.store(false, Ordering::SeqCst);
            Err(format!("shield thread failed: {e}"))
        }
    }
}

/// Moves the wallet's spendable balance outside the Ironwood pool (mature transparent,
/// Sapling and Orchard) into the wallet's own Ironwood address (ZIP 258). Needs the
/// network, so the killswitch applies.
pub async fn wallet_shield_to_ironwood() -> Result<String, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return Err("wallet is syncing - wait for it to finish".into());
    }
    let mut svc = take_wallet().ok_or_else(closed_wallet_err)?;
    if let Err(e) = ensure_route(&mut svc) {
        put_back(svc);
        return Err(e);
    }
    let joined = tokio::task::spawn_blocking(move || {
        let res = svc.shield_to_ironwood().map(|sent| sent.txid);
        (res, svc)
    })
    .await;
    match joined {
        Ok((res, svc_back)) => {
            put_back(svc_back);
            res.map_err(|e| crate::tor_proxy::redact(&e.to_string()))
        }
        Err(e) => {
            WALLET_OUT.store(false, Ordering::SeqCst);
            Err(format!("shield thread failed: {e}"))
        }
    }
}

pub fn format_amount_string(zatoshis: u64) -> String {
    qevranta_core::format_zmr(zatoshis)
}

/// Hand the embedded Tor the app-private data directory. Must run before the
/// first start: the embedded client stores its state path once per process.
/// Every platform uses the embedded client now, so every platform stages a
/// directory (path_provider's application support directory on Android; the
/// wallet's app-data directory on desktop).
pub fn tor_set_datadir(path: String) -> Result<String, String> {
    crate::tor_embedded_abi::set_datadir(&path)?;
    Ok("datadir staged".to_string())
}

/// Result of parsing a backup: the words go straight into the existing restore flow.
pub struct BackupInfo {
    pub words: String,
    pub network: String,
    pub birthday: u32,
    pub coin: String,
}

fn network_name(n: &Network) -> &'static str {
    match n {
        Network::Mainnet => "mainnet",
        Network::Testnet => "testnet",
        Network::Regtest => "regtest",
    }
}

/// Export an encrypted seed backup. Needs the wallet passphrase, because the
/// seed is revealed only after it verifies, and a separate backup passphrase.
/// Returns the envelope JSON; Dart writes it to a file.
///
/// The backup seal derives its own key (Argon2id, slow by design), so the work
/// runs on spawn_blocking like wallet_open: an inline call would stall the
/// shared async executor.
pub async fn wallet_export_backup(wallet_passphrase: String, backup_passphrase: String) -> Result<String, String> {
    ensure_not_busy()?;
    let svc = match take_wallet() {
        Some(s) => s,
        None => return Err(closed_wallet_err()),
    };
    let joined = tokio::task::spawn_blocking(move || {
        let res = (|| -> Result<String, String> {
            let seed = svc.wallet.reveal_seed(&wallet_passphrase).map_err(|e| e.to_string())?;
            let created_at = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let payload = qevranta_core::backup::BackupPayload {
                seed_phrase: seed.phrase().to_string(),
                network: network_name(&svc.network()).to_string(),
                birthday: svc.wallet.sync_state().birthday,
                created_at,
                coin: svc.wallet.coin().to_string(),
            };
            qevranta_core::backup::seal(&payload, &backup_passphrase)
        })();
        (res, svc)
    })
    .await;
    match joined {
        Ok((res, svc_back)) => {
            put_back(svc_back);
            res
        }
        Err(e) => {
            WALLET_OUT.store(false, Ordering::SeqCst);
            Err(format!("backup thread failed: {e}"))
        }
    }
}

/// Wrong-passphrase attempts on backup opens. Separate from the wallet re-auth gate so
/// guessing a backup passphrase does not share or reset the wallet's counter.
static BACKUP_ATTEMPTS: once_cell::sync::Lazy<Mutex<(u32, Option<std::time::Instant>)>> =
    once_cell::sync::Lazy::new(|| Mutex::new((0, None)));

fn backup_lock_remaining() -> Option<std::time::Duration> {
    let mut st = BACKUP_ATTEMPTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(until) = st.1 {
        let now = std::time::Instant::now();
        if now < until {
            return Some(until.duration_since(now));
        }
        *st = (0, None);
    }
    None
}

fn note_backup_result(ok: bool) {
    let mut st = BACKUP_ATTEMPTS.lock().unwrap_or_else(|e| e.into_inner());
    if ok {
        *st = (0, None);
    } else {
        st.0 = st.0.saturating_add(1);
        if st.0 >= MAX_VERIFY_FAILS {
            st.0 = 0;
            st.1 = Some(std::time::Instant::now() + VERIFY_LOCKOUT);
        }
    }
}

/// Decrypt a backup and return what the existing restore flow needs. Repeated wrong
/// passphrases are locked out with the same limits as the wallet re-auth gate.
pub fn wallet_parse_backup(backup_json: String, backup_passphrase: String) -> Result<BackupInfo, String> {
    if let Some(rem) = backup_lock_remaining() {
        return Err(format!(
            "too many wrong backup passphrase attempts. Try again in {}s.",
            rem.as_secs().saturating_add(1)
        ));
    }
    let p = match qevranta_core::backup::open(&backup_json, &backup_passphrase) {
        Ok(p) => {
            note_backup_result(true);
            p
        }
        Err(e) => {
            // A damaged or non-backup file is not a passphrase guess; only a wrong
            // passphrase counts toward the lockout.
            if e.starts_with("wrong backup passphrase") {
                note_backup_result(false);
            }
            return Err(e);
        }
    };
    Ok(BackupInfo {
        words: p.seed_phrase.clone(),
        network: p.network.clone(),
        birthday: p.birthday,
        coin: p.coin.clone(),
    })
}

/// Wrong-passphrase attempts on the open wallet, for the re-auth gate. After
/// MAX_VERIFY_FAILS consecutive wrong guesses, further tries fail until
/// VERIFY_LOCKOUT has passed. Reset by a correct passphrase or by closing the wallet.
const MAX_VERIFY_FAILS: u32 = 5;
const VERIFY_LOCKOUT: std::time::Duration = std::time::Duration::from_secs(60);
static VERIFY_ATTEMPTS: once_cell::sync::Lazy<Mutex<(u32, Option<std::time::Instant>)>> =
    once_cell::sync::Lazy::new(|| Mutex::new((0, None)));

fn verify_lock_remaining() -> Option<std::time::Duration> {
    let mut st = VERIFY_ATTEMPTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(until) = st.1 {
        let now = std::time::Instant::now();
        if now < until {
            return Some(until.duration_since(now));
        }
        // Lockout elapsed: start a fresh round.
        *st = (0, None);
    }
    None
}

fn note_verify_result(ok: bool) {
    let mut st = VERIFY_ATTEMPTS.lock().unwrap_or_else(|e| e.into_inner());
    if ok {
        *st = (0, None);
    } else {
        st.0 = st.0.saturating_add(1);
        if st.0 >= MAX_VERIFY_FAILS {
            st.0 = 0;
            st.1 = Some(std::time::Instant::now() + VERIFY_LOCKOUT);
        }
    }
}

/// Ask the wallet whether `passphrase` is correct, with the attempt gate. The KDF runs
/// on the wallet file (see `Wallet::verify_passphrase`), so a guess costs the full KDF.
fn gated_verify(wallet: &qevranta_core::zec::wallet::Wallet, passphrase: &str) -> Result<bool, String> {
    if let Some(rem) = verify_lock_remaining() {
        return Err(format!(
            "too many wrong passphrase attempts. Try again in {}s.",
            rem.as_secs().saturating_add(1)
        ));
    }
    let ok = wallet.verify_passphrase(passphrase).map_err(|e| e.to_string())?;
    note_verify_result(ok);
    Ok(ok)
}

/// Reveal the wallet's seed phrase (Settings > Export wallet details). Needs the
/// wallet passphrase, because the seed is revealed only after it verifies. The
/// returned phrase is meant only for display behind a tap-to-reveal; it is never
/// logged. Fails closed on a wrong passphrase or a watch-only wallet (no seed).
///
pub async fn wallet_reveal_seed(passphrase: String) -> Result<String, String> {
    ensure_not_busy()?;
    let svc = match take_wallet() {
        Some(s) => s,
        None => return Err(closed_wallet_err()),
    };
    let joined = tokio::task::spawn_blocking(move || {
        let res = (|| -> Result<String, String> {
            if !gated_verify(&svc.wallet, &passphrase)? {
                return Err("wrong passphrase (or the wallet file was modified)".to_string());
            }
            svc.wallet
                .reveal_seed(&passphrase)
                .map(|s| s.phrase().to_string())
                .map_err(|e| e.to_string())
        })();
        (res, svc)
    })
    .await;
    match joined {
        Ok((res, svc_back)) => {
            put_back(svc_back);
            res
        }
        Err(e) => {
            WALLET_OUT.store(false, Ordering::SeqCst);
            Err(format!("reveal thread failed: {e}"))
        }
    }
}

/// Confirm the wallet passphrase against the open wallet, for re-authenticating
/// a send on desktop. Separate from the reveal path: the seed is never returned
/// here, and repeated wrong guesses are locked out. Fails closed: any error or
/// lockout reads as not confirmed.
///
pub async fn wallet_verify_passphrase(passphrase: String) -> Result<bool, String> {
    ensure_not_busy()?;
    // Take the wallet out for the blocking work (same pattern as preview/send):
    // the mutex is never held across the await, so other FFI calls keep serving.
    let svc = match take_wallet() {
        Some(s) => s,
        None => return Err(closed_wallet_err()),
    };
    let joined = tokio::task::spawn_blocking(move || {
        let ok = gated_verify(&svc.wallet, &passphrase).unwrap_or(false);
        (ok, svc)
    })
    .await;
    match joined {
        Ok((ok, svc_back)) => {
            put_back(svc_back);
            Ok(ok)
        }
        Err(e) => {
            WALLET_OUT.store(false, Ordering::SeqCst);
            Err(format!("verify thread failed: {e}"))
        }
    }
}

// ---------------------------------------------------------------------------
// Swaps (Trocador / SageSwap)
// ---------------------------------------------------------------------------

use qevranta_core::zec::swap::{self as swaplib, ProviderOffer, SwapCoin};

/// One partner exchange's offer inside a provider quote (FRB-friendly mirror
/// of `qevranta_core::zec::swap::ExchangeOffer`).
pub struct SwapExchangeOffer {
    pub exchange: String,
    pub amount_to: String,
    pub kycrating: String,
    pub logpolicy: String,
    pub eta: Option<u32>,
    pub waste: Option<f64>,
    pub insurance: Option<u32>,
    pub amount_to_usd: Option<String>,
}

/// One provider's answer to "quote from -> to for this amount".
pub struct SwapProviderOffer {
    pub provider: String,
    pub from_coin: String,
    pub to_coin: String,
    pub amount_from: String,
    pub amount_to: String,
    pub quote_id: String,
    pub min: Option<String>,
    pub max: Option<String>,
    pub valid_for_secs: Option<u64>,
    pub fetched_at: u64,
    pub exchanges: Vec<SwapExchangeOffer>,
}

/// A ranked list of provider offers for one (from, to, amount) request.
pub struct SwapQuoteResult {
    pub from_coin: String,
    pub to_coin: String,
    pub amount_from: String,
    pub offers: Vec<SwapProviderOffer>,
    pub notes: Vec<String>,
}

/// The wallet-side default payout address for a swap: the open wallet's
/// shielded receiving address (its latest unified address). The swap screen
/// shows "Open wallet name - address" and lets the user override it with any
/// other address (a transparent ZEC address, another wallet, ...).
///
/// Returns `(coin_key, label, address)` where `coin_key` is `zec_shielded` /
/// `zec_transparent` / `zmr` - matching the SwapCoin keys the swap screen uses.
pub async fn wallet_swap_default_address() -> Result<SwapAddress, String> {
    if SYNCING.load(Ordering::SeqCst) {
        // Addresses and coin are local and cached, so the swap screen can still
        // prefill the open wallet's coin and address during a scan.
        let coin_key = {
            let coin = WALLET_COIN
                .lock()
                .unwrap()
                .clone()
                .ok_or_else(|| "wallet is syncing - wait for it to finish".to_string())?;
            swap_key_for_wallet_coin(&coin).to_string()
        };
        let addr = ADDR_UNIFIED
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| "wallet is syncing - wait for it to finish".to_string())?;
        let label = format!(
            "Open {} wallet - shielded",
            if coin_key.starts_with("zec") { "Zcash" } else { "Zecnero" }
        );
        return Ok(SwapAddress {
            coin: coin_key,
            label,
            address: addr,
        });
    }
    let mut guard = lock_wallet();
    let svc = guard.as_mut().ok_or_else(closed_wallet_err)?;
    let coin_key = swap_key_for_wallet_coin(&svc.wallet.coin().to_string()).to_string();
    let addr = svc.unified_address().map_err(|e| e.to_string())?.address;
    Ok(SwapAddress {
        label: format!(
            "Open {} wallet - shielded",
            if coin_key.starts_with("zec") { "Zcash" } else { "Zecnero" }
        ),
        coin: coin_key,
        address: addr,
    })
}

/// The wallet-side default payout address specific to the requested coin
/// (`zec_shielded` | `zec_transparent` | `zmr`): shielded returns the unified
/// (shielded) address; transparent returns the wallet's transparent receive
/// address; zmr returns its unified address.
pub async fn wallet_swap_address(coin: String) -> Result<String, String> {
    let c = coin.trim().to_ascii_lowercase();
    if SYNCING.load(Ordering::SeqCst) {
        // Cached addresses: the unified address for shielded/ZMR, the transparent
        // one for zec_transparent. Local only, so it still works during a scan.
        return match c.as_str() {
            "zec_shielded" | "zmr" | "zcash" | "zecnero" => ADDR_UNIFIED
                .lock()
                .unwrap()
                .clone()
                .ok_or_else(|| "wallet is syncing - wait for it to finish".into()),
            "zec_transparent" => ADDR_TRANSPARENT
                .lock()
                .unwrap()
                .clone()
                .ok_or_else(|| "wallet is syncing - wait for it to finish".into()),
            other => Err(format!("not a wallet coin: {other}")),
        };
    }
    let mut guard = lock_wallet();
    let svc = guard.as_mut().ok_or_else(closed_wallet_err)?;
    match c.as_str() {
        "zec_shielded" | "zmr" | "zcash" | "zecnero" => {
            Ok(svc.unified_address().map_err(|e| e.to_string())?.address)
        }
        "zec_transparent" => {
            // `receive_address` can derive a new address, which the cache (filled from
            // `current_addresses`) would not have. Store what was handed out so the syncing
            // path returns the same address.
            let a = svc.wallet.receive_address().map_err(|e| e.to_string())?.address;
            *ADDR_TRANSPARENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(a.clone());
            Ok(a)
        }
        other => Err(format!("not a wallet coin: {other}")),
    }
}

/// The open wallet's coin as a swap coin key (`zec_shielded` for a Zcash
/// wallet, `zmr` for a Zecnero wallet), for pre-selecting the sender or
/// receiver coin in the swap screen. Served from the coin cache during a sync.
pub fn wallet_swap_coin() -> Result<String, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return WALLET_COIN
            .lock()
            .unwrap()
            .clone()
            .map(|c| swap_key_for_wallet_coin(&c).to_string())
            .ok_or_else(|| "wallet is syncing - wait for it to finish".into());
    }
    let guard = lock_wallet();
    let svc = guard.as_ref().ok_or_else(closed_wallet_err)?;
    Ok(swap_key_for_wallet_coin(&svc.wallet.coin().to_string()).to_string())
}

/// All coins the swap screen offers, in display order: key + label.
pub fn swap_coins() -> Vec<SwapCoinInfo> {
    SwapCoin::ALL
        .iter()
        .map(|c| SwapCoinInfo {
            key: c.key().to_string(),
            label: c.label().to_string(),
            wallet_coin: c.is_wallet_coin(),
        })
        .collect()
}

/// A ranked list of provider offers for one (from, to, amount) request.
pub async fn swap_quote(
    from_coin: String,
    to_coin: String,
    amount: String,
) -> Result<SwapQuoteResult, String> {
    let from = parse_swap_coin(&from_coin)?;
    let to = parse_swap_coin(&to_coin)?;
    let client = swap_client()?;
    let quotes = tokio::task::spawn_blocking(move || swaplib::quote_all(&client, from, to, &amount))
        .await
        .map_err(|e| format!("quote thread failed: {e}"))?;
    Ok(SwapQuoteResult {
        from_coin: quotes.from_coin.key().to_string(),
        to_coin: quotes.to_coin.key().to_string(),
        amount_from: quotes.amount_from,
        offers: quotes
            .offers
            .into_iter()
            .map(|o| SwapProviderOffer {
                provider: o.provider.to_string(),
                from_coin: o.from_coin.key().to_string(),
                to_coin: o.to_coin.key().to_string(),
                amount_from: o.amount_from,
                amount_to: o.amount_to,
                quote_id: o.quote_id,
                min: o.min,
                max: o.max,
                valid_for_secs: o.valid_for_secs,
                fetched_at: o.fetched_at,
                exchanges: o
                    .exchanges
                    .into_iter()
                    .map(|e| SwapExchangeOffer {
                        exchange: e.exchange,
                        amount_to: e.amount_to,
                        kycrating: e.kycrating,
                        logpolicy: e.logpolicy,
                        eta: e.eta,
                        waste: e.waste,
                        insurance: e.insurance,
                        amount_to_usd: e.amount_to_usd,
                    })
                    .collect(),
            })
            .collect(),
        notes: quotes.notes,
    })
}

/// Create a swap from a chosen offer. `payout_address` is where the converted
/// funds go (the user's wallet-side address); `refund_address` is the wallet
/// refund address for the from-coin when the provider takes one.
pub async fn swap_create(
    from_coin: String,
    to_coin: String,
    amount_from: String,
    provider: String,
    quote_id: String,
    payout_address: String,
    refund_address: Option<String>,
) -> Result<SwapRecord, String> {
    // The swap record is written to the wallet's swap sidecar the moment the
    // provider gives us a deposit address. While a sync/send holds the wallet
    // out of the static there is no wallet to record into, and a created swap
    // that is never saved is a swap the user can lose track of. Refuse up
    // front, before anything is created at the provider.
    if SYNCING.load(Ordering::SeqCst) || WALLET_OUT.load(Ordering::SeqCst) {
        return Err("the wallet is busy with a sync or send. Try again when it finishes.".into());
    }
    let from = parse_swap_coin(&from_coin)?;
    let to = parse_swap_coin(&to_coin)?;
    let kind = provider.trim().to_ascii_lowercase();
    let kind = if kind == "sageswap" || kind == "sage" {
        swaplib::SwapProviderKind::SageSwap
    } else {
        swaplib::SwapProviderKind::Trocador
    };
    let client = swap_client()?;
    let offer = ProviderOffer {
        provider: kind,
        from_coin: from,
        to_coin: to,
        amount_from: amount_from.clone(),
        amount_to: String::new(),
        quote_id,
        min: None,
        max: None,
        valid_for_secs: None,
        fetched_at: 0,
        exchanges: Vec::new(),
    };
    let p = swaplib::provider_for(kind);
    let swap = tokio::task::spawn_blocking(move || {
        p.create(&client, &offer, &payout_address, refund_address.as_deref())
    })
    .await
    .map_err(|e| format!("create thread failed: {e}"))?
    .map_err(|e| e.to_string())?;
    // Persist the swap in the wallet's exchange data. A failure here must not
    // be silent: the swap exists at the provider, so hand the deposit address
    // back in the error message rather than dropping the record.
    let mut guard = lock_wallet();
    let recorded = match guard.as_mut() {
        Some(svc) => svc.wallet.record_swap(swap.clone()).map_err(|e| e.to_string()),
        None => Err(closed_wallet_err()),
    };
    if let Err(e) = recorded {
        return Err(format!(
            "swap created at {} but could not be saved ({}). Send exactly {} {} to {} to complete it.",
            kind,
            e,
            swap.amount_from,
            swap.from_coin.key(),
            swap.deposit_address
        ));
    }
    Ok(swap_to_record(swap))
}

/// Refresh one swap's status from its provider.
pub async fn swap_status(id: String) -> Result<SwapRecord, String> {
    // The refreshed record is written back to the swap sidecar, so this needs
    // the wallet in the static: refuse while a sync/send holds it out rather
    // than reporting a misleading "no wallet open".
    if SYNCING.load(Ordering::SeqCst) || WALLET_OUT.load(Ordering::SeqCst) {
        return Err("the wallet is busy with a sync or send. Try again when it finishes.".into());
    }
    let client = swap_client()?;
    // Look up the provider while holding the lock, then release it before the
    // network call: a MutexGuard must not live across an await.
    let stored = {
        let guard = lock_wallet();
        let svc = guard.as_ref().ok_or_else(closed_wallet_err)?;
        let swaps = svc.wallet.list_swaps();
        swaps.into_iter().find(|s| s.id == id).ok_or("swap not found")?
    };
    let p = swaplib::provider_for(stored.provider);
    let s = tokio::task::spawn_blocking(move || p.status(&client, &stored))
        .await
        .map_err(|e| format!("status thread failed: {e}"))?
        .map_err(|e| e.to_string())?;
    let mut guard = lock_wallet();
    if let Some(svc) = guard.as_mut() {
        let _ = svc.wallet.record_swap(s.clone());
    }
    Ok(swap_to_record(s))
}

/// All recorded swaps (newest last), from the wallet file.
pub fn swap_list() -> Result<Vec<SwapRecord>, String> {
    let guard = lock_wallet();
    let svc = guard.as_ref().ok_or_else(closed_wallet_err)?;
    Ok(svc.wallet.list_swaps().into_iter().map(swap_to_record).collect())
}

fn parse_swap_coin(s: &str) -> Result<SwapCoin, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "zec_shielded" | "zec shielded" | "zec" => Ok(SwapCoin::ZecShielded),
        "zec_transparent" | "zec transparent" => Ok(SwapCoin::ZecTransparent),
        "zmr" => Ok(SwapCoin::Zmr),
        "xmr" => Ok(SwapCoin::Xmr),
        "btc" => Ok(SwapCoin::Btc),
        "ltc" => Ok(SwapCoin::Ltc),
        "bch" => Ok(SwapCoin::Bch),
        "eth" => Ok(SwapCoin::Eth),
        other => Err(format!("unknown swap coin: {other}")),
    }
}

/// Build the swap HTTP client: same SOCKS proxy the node RPC uses (Arti), so
/// swap traffic goes through Tor and never through a Qevranta server.
fn swap_client() -> Result<swaplib::SwapClient, String> {
    let proxy = crate::tor_proxy::tor_proxy();
    swaplib::SwapClient::new(
        proxy.as_deref(),
        qevranta_core::zec::swap::embedded_trocador_key(),
        qevranta_core::zec::swap::embedded_sageswap_key(),
    )
    .map_err(|e| e.to_string())
}

fn swap_to_record(s: swaplib::Swap) -> SwapRecord {
    SwapRecord {
        id: s.id,
        provider: s.provider.to_string(),
        from_coin: s.from_coin.key().to_string(),
        to_coin: s.to_coin.key().to_string(),
        amount_from: s.amount_from,
        amount_to: s.amount_to,
        deposit_address: s.deposit_address,
        payout_address: s.payout_address,
        refund_address: s.refund_address,
        status: s.status,
        created: s.created,
        updated: s.updated,
    }
}

pub struct SwapCoinInfo {
    pub key: String,
    pub label: String,
    pub wallet_coin: bool,
}

pub struct SwapAddress {
    pub coin: String,
    pub label: String,
    pub address: String,
}

pub struct SwapRecord {
    pub id: String,
    pub provider: String,
    pub from_coin: String,
    pub to_coin: String,
    pub amount_from: String,
    pub amount_to: String,
    pub deposit_address: String,
    pub payout_address: String,
    pub refund_address: Option<String>,
    pub status: String,
    pub created: u64,
    pub updated: u64,
}

#[cfg(test)]
mod tests {
    use super::{build_rpc, is_onion_host, Network, ZcashCoin};

    // A route that has no onion (ZEC testnet's public node) must still take the Tor proxy
    // when Tor is on, and must not take one when it is off. Nothing after build_rpc may clear it.
    #[test]
    fn public_route_keeps_the_tor_proxy_setting() {
        let with_tor = build_rpc(None, true, &Network::Testnet, ZcashCoin::Zcash).unwrap();
        assert_eq!(with_tor.socks_proxy_url, crate::tor_proxy::tor_proxy());
        let without = build_rpc(None, false, &Network::Testnet, ZcashCoin::Zcash).unwrap();
        assert_eq!(without.socks_proxy_url, None);
    }

    #[test]
    fn onion_host_matches_only_an_onion_domain() {
        for ok in [
            "http://abc.onion",
            "http://abc.onion:9077",
            "http://abc.onion:9077/",
            "http://ABC.ONION:80",
            "socks5://user:pass@abc.onion:9050",
        ] {
            assert!(is_onion_host(ok), "{ok}");
        }
        for bad in [
            "http://example.onion.example.com",
            "http://onion.example.com",
            "http://example.com/onion",
            "http://example.com/?x=.onion",
            "https://127.0.0.1:8232",
            "http://notonion",
            "",
        ] {
            assert!(!is_onion_host(bad), "{bad}");
        }
    }
}
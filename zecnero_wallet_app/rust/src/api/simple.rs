//! FFI surface for the Flutter wallet.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use zecnero_core::{format_zmr, parse_zmr, Network, NodeMode, RpcConfig, WalletService};

static WALLET: once_cell::sync::Lazy<Mutex<Option<WalletService>>> =
    once_cell::sync::Lazy::new(|| Mutex::new(None));

/// True while a long blocking operation (sync) has temporarily moved the
/// wallet out of the static.
static SYNCING: AtomicBool = AtomicBool::new(false);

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

/// Mainnet's default node: the Qevranta mainnet onion on the VPS (gateway on
/// 127.0.0.1:9091, forwarded by Tor). An onion address, so it works only with
/// Tor routing - which the wallet refuses to turn off for onions anyway.
const MAINNET_DEFAULT_NODE: Option<&str> =
    Some("http://cjyw4wz3azc7iuif4z6xnatcnxz2ukgj7patjqhxfx2g3rwchabumgad.onion:9091");

#[derive(Clone)]
pub struct NodeSelection {
    pub url: Option<String>, // None = default public node for the network
    pub use_tor: bool,
}

impl Default for NodeSelection {
    fn default() -> Self {
        Self { url: None, use_tor: true }
    }
}

static NODE_SELECTION: once_cell::sync::Lazy<Mutex<NodeSelection>> =
    once_cell::sync::Lazy::new(|| Mutex::new(NodeSelection::default()));

pub struct WalletBalance {
    /// Confirmed Orchard funds not locked by a pending send, plus Sapling before NU2 on the
    /// Testnet. What a send can use now.
    pub spendable_zmr: String,
    /// Change from our own unconfirmed sends.
    pub pending_zmr: String,
    /// Mined coins that are not yet mature (under 100 confirmations).
    pub maturing_zmr: String,
    /// Mature transparent coins that must be shielded before they can be spent.
    pub shieldable_zmr: String,
    /// Sapling funds that can no longer be spent (the Testnet after NU2).
    pub sapling_frozen_zmr: String,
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
    pub net_zmr: String,
    pub fee_zmr: Option<String>,
    pub is_coinbase: bool,
    pub shielded: bool,
    pub orchard: bool,
    pub memos: Vec<String>,
}

pub struct SendFeePreview {
    pub to: String,
    pub amount_zmr: String,
    pub fee_zmr: String,
    pub inputs: u32,
    pub is_sweep: bool,
}

pub struct ExportBundle {
    pub unified_address: String,
    pub viewing_key: String,
}

fn parse_network(s: &str) -> Result<Network, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "testnet" => Ok(Network::Testnet),
        "mainnet" => Ok(Network::Mainnet),
        "regtest" => Ok(Network::Regtest),
        other => Err(format!("unknown network: {other}")),
    }
}

/// A .onion node is reachable only through Tor. With Tor off it is refused, so
/// the wallet never tries a route that cannot work.
fn refuse_onion_without_tor(url: &str, use_tor: bool) -> Result<(), String> {
    if !use_tor && url.to_ascii_lowercase().contains(".onion") {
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
    if url.to_ascii_lowercase().contains(".onion") { 120 } else { 30 }
}

fn build_rpc(url: Option<&String>, use_tor: bool, network: &Network) -> Result<RpcConfig, String> {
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
            let mut c = match network {
                Network::Mainnet => match MAINNET_DEFAULT_NODE {
                    Some(onion) => {
                        let mut c = RpcConfig {
                            url: onion.to_string(),
                            cookie_path: None,
                            timeout_secs: timeout_for(onion),
                            mode: NodeMode::Custom,
                            socks_proxy_url: None,
                        };
                        c.socks_proxy_url = None;
                        c
                    }
                    None => {
                        return Err("mainnet has no default node yet - set one in Settings, or wait for the Qevranta mainnet onion.".into())
                    }
                },
                _ => RpcConfig::public(*network).map_err(|e| e.to_string())?,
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

fn server_for(network: &Network) -> Result<RpcConfig, String> {
    let sel = NODE_SELECTION.lock().unwrap().clone();
    build_rpc(sel.url.as_ref(), sel.use_tor, network)
}

/// Applies the current node selection to a wallet. If the selection cannot be
/// built, the wallet gets a dead route instead of an older one.
fn apply_selection(svc: &mut WalletService) -> Result<(), String> {
    let cfg = server_for(&svc.network())?;
    svc.wallet
        .set_rpc_config(cfg)
        .map_err(|e| format!("set_rpc_config: {e}"))
}

/// Points the wallet at the current Tor route. Fails with the real reason if
/// Tor is not connected, so a stale or dead route is never used.
fn ensure_route(svc: &mut WalletService) -> Result<(), String> {
    let sel = NODE_SELECTION.lock().unwrap().clone();
    if sel.use_tor {
        crate::tor_embedded_abi::require_connected()?;
    }
    let cfg = build_rpc(sel.url.as_ref(), sel.use_tor, &svc.network())?;
    svc.wallet
        .set_rpc_config(cfg)
        .map_err(|e| format!("set_rpc_config: {e}"))
}

/// Takes the wallet out of the static for a long operation.
fn take_wallet() -> Option<WalletService> {
    let taken = WALLET.lock().unwrap().take();
    if taken.is_some() {
        WALLET_OUT.store(true, Ordering::SeqCst);
    }
    taken
}

/// Puts a wallet taken for a long operation back, with the node selection the
/// user has chosen since it was taken. Falls back to a dead route on failure,
/// since it cannot return an error to the caller.
fn put_back(mut svc: WalletService) {
    if apply_selection(&mut svc).is_err() {
        let _ = svc.wallet.set_rpc_config(dead_config());
    }
    *WALLET.lock().unwrap() = Some(svc);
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
            let cur = NODE_SELECTION.lock().unwrap();
            cur.url == url && cur.use_tor == use_tor
        };
        if same {
            return Ok("node set".to_string());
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
    let mut guard = WALLET.lock().unwrap();
    if let Some(svc) = guard.as_mut() {
        // Build the new config before anything changes. If it fails, the
        // wallet and the saved selection both stay as they were.
        let net = svc.network();
        let cfg = build_rpc(next.url.as_ref(), next.use_tor, &net)?;
        svc.wallet
            .set_rpc_config(cfg)
            .map_err(|e| format!("set_rpc_config: {e}"))?;
    }
    *NODE_SELECTION.lock().unwrap() = next;
    Ok("node set".to_string())
}

pub fn init_tor(arti_bin: String) -> Result<String, String> {
    // The parameter remains in the FFI signature (generated bindings, and the
    // Dart seam keeps passing the old arti path) but the embedded client never
    // spawns a binary. Kept for interface stability; ignored.
    let _ = arti_bin;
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
    *WALLET.lock().unwrap() = None;
    "closed".to_string()
}

/// The network of the open wallet, for filtering the node directory in
/// Settings. Local only: no node call, and the wallet is only borrowed.
pub fn wallet_network() -> Result<String, String> {
    let guard = WALLET.lock().unwrap();
    let svc = guard.as_ref().ok_or("no wallet open")?;
    Ok(match svc.network() {
        Network::Mainnet => "mainnet".to_string(),
        Network::Testnet => "testnet".to_string(),
        Network::Regtest => "regtest".to_string(),
    })
}

#[flutter_rust_bridge::frb(init)]
pub fn init_app() {
    flutter_rust_bridge::setup_default_user_utils();
}

pub async fn wallet_create(path: String, passphrase: String, network: String) -> Result<String, String> {
    // Refuse while another wallet is mid-operation: inserting a new wallet
    // now means put_back() would clobber it with the old one on return.
    if SYNCING.load(Ordering::SeqCst) || WALLET_OUT.load(Ordering::SeqCst) {
        return Err("the wallet is busy with a sync or send. Try again when it finishes.".into());
    }
    *WALLET.lock().unwrap() = None;
    let net = parse_network(&network)?;
    let rpc = server_for(&net)?;
    let path_p = std::path::PathBuf::from(path);
    let (svc, seed) = tokio::task::spawn_blocking(move || WalletService::create(&path_p, &passphrase, net, rpc))
        .await.map_err(|e| format!("join error: {e}"))?.map_err(|e| e.to_string())?;
    let words = seed.phrase().to_string();
    *WALLET.lock().unwrap() = Some(svc);
    Ok(words)
}

pub async fn wallet_restore(path: String, passphrase: String, words: String, network: String, birthday: Option<u32>) -> Result<String, String> {
    // Refuse while another wallet is mid-operation (same guard as create).
    if SYNCING.load(Ordering::SeqCst) || WALLET_OUT.load(Ordering::SeqCst) {
        return Err("the wallet is busy with a sync or send. Try again when it finishes.".into());
    }
    *WALLET.lock().unwrap() = None;
    let net = parse_network(&network)?;
    let rpc = server_for(&net)?;
    let path_p = std::path::PathBuf::from(path);
    let svc = tokio::task::spawn_blocking(move || WalletService::restore(&path_p, &passphrase, &words, net, rpc, birthday))
        .await.map_err(|e| format!("join error: {e}"))?.map_err(|e| e.to_string())?;
    *WALLET.lock().unwrap() = Some(svc);
    Ok("restored".to_string())
}

pub async fn wallet_open(path: String, passphrase: String) -> Result<String, String> {
    // Refuse while another wallet is mid-operation: opening B while A syncs
    // would let A's put_back() clobber B with A's keys — the wrong wallet
    // served under the new wallet's name. Refusal is fail-closed and retriable.
    if SYNCING.load(Ordering::SeqCst) || WALLET_OUT.load(Ordering::SeqCst) {
        return Err("the wallet is busy with a sync or send. Try again when it finishes.".into());
    }
    *WALLET.lock().unwrap() = None;
    let path_p = std::path::PathBuf::from(path);
    let mut svc = tokio::task::spawn_blocking(move || WalletService::open(&path_p, &passphrase))
        .await.map_err(|e| format!("join error: {e}"))?.map_err(|e| e.to_string())?;
    // Apply the current selection BEFORE the wallet becomes visible, so no call
    // can run on the route saved in the wallet file. Configuration errors are
    // surfaced: the user sees why the wallet cannot be used online. Tor does
    // NOT need to be connected here - offline features (balance, history)
    // still work, and the killswitch blocks network operations until it is.
    apply_selection(&mut svc)?;
    *WALLET.lock().unwrap() = Some(svc);
    Ok("opened".to_string())
}

pub async fn wallet_unified_address() -> Result<String, String> {
    let mut guard = WALLET.lock().unwrap();
    let svc = guard.as_mut().ok_or("no wallet open")?;
    Ok(svc.unified_address().map_err(|e| e.to_string())?.address)
}

/// Fresh unified receive address via the same upstream path the payment
/// processor uses for invoices (proven nutest1... addresses).
pub async fn wallet_receive_address() -> Result<String, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return Err("wallet is syncing - wait for it to finish".into());
    }
    let mut guard = WALLET.lock().unwrap();
    let svc = guard.as_mut().ok_or("no wallet open")?;
    let a = svc
        .wallet
        .new_deposit_address(
            zecnero_core::zec::exchange::DepositAddressKind::Unified,
            None,
        )
        .map_err(|e| e.to_string())?;
    Ok(a.address)
}

/// The wallet's transparent (P2PKH) receive address: what a mining pool pays
/// its block rewards to. Derived from the wallet key, no node call, and the
/// address does not change until it has been used. This is NOT a payment
/// address - Zecnero payments are shielded; transparent addresses only
/// receive mined coins (see Wallet::receive_address, API v3).
pub async fn wallet_mining_address() -> Result<String, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return Err("wallet is syncing - wait for it to finish".into());
    }
    let mut guard = WALLET.lock().unwrap();
    let svc = guard.as_mut().ok_or("no wallet open")?;
    let a = svc
        .wallet
        .receive_address()
        .map_err(|e| e.to_string())?;
    Ok(a.address)
}

/// Exports the unified address + VIEWING key only (uivk). Upstream zecnero-wallet
/// exposes no spend-key export (only export_viewing_keys at wallet.rs:588), so
/// spend authority cannot leave the wallet through this API. Passphrase is
/// re-confirmed against the wallet KDF on the Rust side; wrong passphrase fails
/// closed. Present as high-consequence in the UI.
///
/// KDF note: export_viewing_keys re-runs the wallet KDF (Argon2id — slow by
/// design), so it runs on spawn_blocking like wallet_open: an inline call would
/// stall the shared async executor that serves every other FFI call.
pub async fn wallet_export_bundle(passphrase: String) -> Result<ExportBundle, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return Err("wallet is syncing - wait for it to finish".into());
    }
    let svc = match take_wallet() {
        Some(s) => s,
        None => return Err("no wallet open".into()),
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
    let mut guard = WALLET.lock().unwrap();
    let svc = guard.as_mut().ok_or("no wallet open")?;
    let entries = svc.history(limit as usize).map_err(|e| e.to_string())?;
    Ok(entries
        .into_iter()
        .map(|e| {
            let net_zmr = if e.net >= 0 {
                format_zmr(e.net as u64)
            } else {
                format!("-{}", format_zmr((-e.net as i128) as u64))
            };
            TxHistoryEntry {
                txid: e.txid,
                height: e.height,
                confirmations: e.confirmations,
                time: e.time,
                net_zmr,
                fee_zmr: e.fee.map(format_zmr),
                is_coinbase: e.is_coinbase,
                shielded: e.shielded,
                orchard: e.orchard,
                memos: e.memos,
            }
        })
        .collect())
}

/// Fee + input preview for the confirm dialog, WITHOUT broadcasting.
/// Does not hold the wallet mutex during the preview computation, the same
/// way wallet_send does, so a slow preview cannot block other calls.
pub async fn wallet_preview_send(
    to: String,
    amount_zmr: String,
    memo: Option<String>,
) -> Result<SendFeePreview, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return Err("wallet is syncing - wait for it to finish".into());
    }
    let amount = parse_zmr(&amount_zmr).map_err(|e| e.to_string())?;
    let mut svc = take_wallet().ok_or("no wallet open")?;
    if let Err(e) = ensure_route(&mut svc) {
        put_back(svc);
        return Err(e);
    }
    let joined = tokio::task::spawn_blocking(move || {
        let res = svc.preview_send_shielded(&to, amount, memo.as_deref());
        (res, svc)
    })
    .await;
    match joined {
        Ok((res, svc_back)) => {
            put_back(svc_back);
            let p = res.map_err(|e| crate::tor_proxy::redact(&e.to_string()))?;
            Ok(SendFeePreview {
                to: p.to,
                amount_zmr: format_zmr(p.amount),
                fee_zmr: format_zmr(p.fee),
                inputs: p.inputs,
                is_sweep: p.is_sweep,
            })
        }
        Err(e) => {
            WALLET_OUT.store(false, Ordering::SeqCst);
            Err(format!("preview thread failed: {e}"))
        }
    }
}

/// Current spendable balance as a ZMR string, for the Send Max button.
pub async fn wallet_spendable() -> Result<String, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return Err("wallet is syncing - wait for it to finish".into());
    }
    let mut guard = WALLET.lock().unwrap();
    let svc = guard.as_mut().ok_or("no wallet open")?;
    let b = svc.wallet.local_balance();
    Ok(format_zmr(b.orchard_spendable + b.shielded_spendable))
}

/// Scan progress. During a sync this reads the cached live atomics.
pub async fn wallet_scan_progress() -> Result<ScanProgress, String> {
    if SYNCING.load(Ordering::SeqCst) {
        if let Some(r) = LIVE_PROGRESS.lock().unwrap().clone() {
            let (scanned, target) = r();
            return Ok(ScanProgress { scanned, target });
        }
        return Err("wallet is syncing".into());
    }
    let guard = WALLET.lock().unwrap();
    let svc = guard.as_ref().ok_or("no wallet open")?;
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
    let guard = WALLET.lock().unwrap();
    let svc = guard.as_ref().ok_or("no wallet open")?;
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

pub async fn wallet_rescan(birthday: Option<u32>) -> Result<String, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return Err("wallet is syncing - wait for it to finish".into());
    }
    let mut guard = WALLET.lock().unwrap();
    let svc = guard.as_mut().ok_or("no wallet open")?;
    let b = svc.reset_scan(birthday).map_err(|e| e.to_string())?;
    Ok(format!("scan reset to {b}"))
}

/// The Home screen figures from a library balance. Spendable is what a send can use now
/// (Orchard, plus Sapling before NU2 on the Testnet). Pending is unconfirmed change from our
/// own sends. Maturing and shieldable are mined coins.
fn balance_view(b: &zecnero_core::Balance) -> WalletBalance {
    WalletBalance {
        spendable_zmr: format_zmr(b.orchard_spendable + b.shielded_spendable),
        pending_zmr: format_zmr(b.pending_incoming + b.shielded_pending + b.orchard_pending),
        maturing_zmr: format_zmr(b.immature),
        shieldable_zmr: format_zmr(b.coinbase_shield_only + b.spendable),
        sapling_frozen_zmr: format_zmr(b.sapling_frozen),
        tip_height: b.tip_height,
    }
}

/// The balance from the last sync, without touching the node. While a sync or send holds
/// the wallet, it reports that instead.
pub fn wallet_local_balance() -> Result<WalletBalance, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return Err("wallet is syncing - wait for it to finish".into());
    }
    let guard = WALLET.lock().unwrap();
    let svc = guard.as_ref().ok_or("no wallet open")?;
    Ok(balance_view(&svc.wallet.local_balance()))
}

/// True while a sync is running - lets the UI distinguish "busy" from "closed".
pub fn wallet_is_syncing() -> bool {
    SYNCING.load(Ordering::SeqCst)
}

pub async fn wallet_sync_and_balance() -> Result<WalletBalance, String> {
    SYNCING.store(true, Ordering::SeqCst);

    if let Some(p) = WALLET.lock().unwrap().as_ref().map(|s| s.wallet.scan_progress()) {
        let reader: ProgressReader = Arc::new(move || {
            (p.scanned.load(Ordering::Relaxed), p.target.load(Ordering::Relaxed))
        });
        *LIVE_PROGRESS.lock().unwrap() = Some(reader);
    }

    let mut svc = match take_wallet() {
        Some(s) => s,
        None => {
            SYNCING.store(false, Ordering::SeqCst);
            *LIVE_PROGRESS.lock().unwrap() = None;
            return Err("no wallet open".into());
        }
    };
    if let Err(e) = ensure_route(&mut svc) {
        put_back(svc);
        SYNCING.store(false, Ordering::SeqCst);
        *LIVE_PROGRESS.lock().unwrap() = None;
        return Err(e);
    }
    let joined = tokio::task::spawn_blocking(move || {
        let res = svc.wallet.sync().and_then(|_| svc.wallet.balance());
        (res, svc)
    })
    .await;

    match joined {
        Ok((res, svc_back)) => {
            put_back(svc_back);
            SYNCING.store(false, Ordering::SeqCst);
            *LIVE_PROGRESS.lock().unwrap() = None;
            let bal = res.map_err(|e| crate::tor_proxy::redact(&e.to_string()))?;
            Ok(balance_view(&bal))
        }
        Err(e) => {
            WALLET_OUT.store(false, Ordering::SeqCst);
            SYNCING.store(false, Ordering::SeqCst);
            *LIVE_PROGRESS.lock().unwrap() = None;
            Err(format!("sync thread failed; wallet left closed to protect state: {e}"))
        }
    }
}

pub async fn wallet_send(to: String, amount_zmr: String, memo: Option<String>) -> Result<String, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return Err("wallet is syncing - wait for it to finish".into());
    }
    let amount = parse_zmr(&amount_zmr).map_err(|e| e.to_string())?;
    let mut svc = take_wallet().ok_or("no wallet open")?;
    if let Err(e) = ensure_route(&mut svc) {
        put_back(svc);
        return Err(e);
    }
    let joined = tokio::task::spawn_blocking(move || {
        let res = svc
            .wallet
            .preview_send_shielded(&to, amount, memo.as_deref())
            .and_then(|p| svc.wallet.confirm_send(&p))
            .map(|sent| sent.txid);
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
            Err(format!("send thread failed: {e}"))
        }
    }
}

pub async fn wallet_shield() -> Result<String, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return Err("wallet is syncing - wait for it to finish".into());
    }
    let mut svc = take_wallet().ok_or("no wallet open")?;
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

pub fn format_zmr_string(zatoshis: u64) -> String {
    zecnero_core::format_zmr(zatoshis)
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
/// KDF note: reveal_seed re-runs the wallet KDF (Argon2id — slow by design) and
/// the backup seal derives its own key too, so both run on spawn_blocking like
/// wallet_open: an inline call would stall the shared async executor.
pub async fn wallet_export_backup(wallet_passphrase: String, backup_passphrase: String) -> Result<String, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return Err("wallet is syncing - wait for it to finish".into());
    }
    let svc = match take_wallet() {
        Some(s) => s,
        None => return Err("no wallet open".into()),
    };
    let joined = tokio::task::spawn_blocking(move || {
        let res = (|| -> Result<String, String> {
            let seed = svc.wallet.reveal_seed(&wallet_passphrase).map_err(|e| e.to_string())?;
            let created_at = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let payload = zecnero_core::backup::BackupPayload {
                seed_phrase: seed.phrase().to_string(),
                network: network_name(&svc.network()).to_string(),
                birthday: svc.wallet.sync_state().birthday,
                created_at,
            };
            zecnero_core::backup::seal(&payload, &backup_passphrase)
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

/// Decrypt a backup and return what the existing restore flow needs.
pub fn wallet_parse_backup(backup_json: String, backup_passphrase: String) -> Result<BackupInfo, String> {
    let p = zecnero_core::backup::open(&backup_json, &backup_passphrase)?;
    Ok(BackupInfo {
        words: p.seed_phrase.clone(),
        network: p.network.clone(),
        birthday: p.birthday,
    })
}

/// Confirm the wallet passphrase against the open wallet, for re-authenticating
/// a send on desktop. Reuses the reveal gate: the seed is returned only when the
/// passphrase verifies, and it is dropped (zeroized) at once. Fails closed: any
/// error reads as not confirmed.
///
/// KDF note: reveal_seed re-runs the wallet KDF (Argon2id — slow by design), so
/// it runs on spawn_blocking like wallet_open: an inline call would stall the
/// shared async executor that serves every other FFI call.
pub async fn wallet_verify_passphrase(passphrase: String) -> Result<bool, String> {
    // Take the wallet out for the blocking KDF (same pattern as preview/send):
    // the mutex is never held across the await, so other FFI calls keep serving.
    let svc = match take_wallet() {
        Some(s) => s,
        None => return Err("no wallet open".into()),
    };
    let joined = tokio::task::spawn_blocking(move || {
        let ok = svc.wallet.reveal_seed(&passphrase).is_ok();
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
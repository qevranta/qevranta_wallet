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

/// The SOCKS5 proxy the wallet uses when routing through Tor.
#[allow(dead_code)]
const TOR_PROXY: &str = "socks5://127.0.0.1:9052";

/// Mainnet's default node. Set this to the Qevranta mainnet onion, for example
/// Some("http://<onion>:9091"), on the day it exists. Until then mainnet create
/// and sync fail with a clear message.
const MAINNET_DEFAULT_NODE: Option<&str> = Some("http://cjyw4wz3azc7iuif4z6xnatcnxz2ukgj7patjqhxfx2g3rwchabumgad.onion:9091");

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
    pub spendable_zmr: String,
    pub orchard_zmr: String,
    pub total_zmr: String,
    pub coinbase_shield_only_zmr: String,
    pub immature_zmr: String,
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

fn build_rpc(url: Option<&String>, use_tor: bool, network: &Network) -> Result<RpcConfig, String> {
    let cfg = match url {
        Some(u) => RpcConfig {
            url: u.trim().trim_end_matches('/').to_string(),
            cookie_path: None,
            timeout_secs: 30,
            mode: NodeMode::Custom,
            socks_proxy_url: if use_tor { crate::tor_proxy::tor_proxy() } else { None },
        },
        None => {
            let mut c = match network {
                Network::Mainnet => match MAINNET_DEFAULT_NODE {
                    Some(onion) => RpcConfig {
                        url: onion.to_string(),
                        cookie_path: None,
                        timeout_secs: 30,
                        mode: NodeMode::Custom,
                        socks_proxy_url: None,
                    },
                    None => {
                        return Err("mainnet has no default node yet - set one in Settings, or wait for the Qevranta mainnet onion.".into())
                    }
                },
                _ => RpcConfig::public(*network).map_err(|e| e.to_string())?,
            };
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
fn apply_selection(svc: &mut WalletService) {
    let cfg = match server_for(&svc.network()) {
        Ok(cfg) => cfg,
        Err(_) => dead_config(),
    };
    if svc.wallet.set_rpc_config(cfg).is_err() {
        let _ = svc.wallet.set_rpc_config(dead_config());
    }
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
/// user has chosen since it was taken.
fn put_back(mut svc: WalletService) {
    apply_selection(&mut svc);
    *WALLET.lock().unwrap() = Some(svc);
    WALLET_OUT.store(false, Ordering::SeqCst);
}

/// Set the node the wallet talks to, and whether to route it through Tor.
/// Refused while the wallet is busy, and refused for an onion node with Tor off.
/// On refusal nothing changes.
pub fn set_node(url: Option<String>, use_tor: bool) -> Result<String, String> {
    if WALLET_OUT.load(Ordering::SeqCst) {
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
    #[cfg(target_os = "android")]
    {
        let _ = arti_bin;
        crate::tor_embedded_abi::init()?;
        return Ok("started".to_string());
    }
    #[cfg(not(target_os = "android"))]
    {
        crate::tor::init_tor(arti_bin)?;
        Ok("started".to_string())
    }
}

pub fn tor_phase() -> String {
    #[cfg(target_os = "android")]
    { return crate::tor_embedded_abi::phase(); }
    #[cfg(not(target_os = "android"))]
    { crate::tor::tor_phase() }
}

pub fn stop_tor() -> String {
    #[cfg(target_os = "android")]
    { crate::tor_embedded_abi::stop(); }
    #[cfg(not(target_os = "android"))]
    { crate::tor::stop_tor(); }
    "stopped".to_string()
}

pub fn wallet_close() -> String {
    *WALLET.lock().unwrap() = None;
    "closed".to_string()
}

#[flutter_rust_bridge::frb(init)]
pub fn init_app() {
    flutter_rust_bridge::setup_default_user_utils();
}

pub async fn wallet_create(path: String, passphrase: String, network: String) -> Result<String, String> {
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
    *WALLET.lock().unwrap() = None;
    let path_p = std::path::PathBuf::from(path);
    let mut svc = tokio::task::spawn_blocking(move || WalletService::open(&path_p, &passphrase))
        .await.map_err(|e| format!("join error: {e}"))?.map_err(|e| e.to_string())?;
    // Apply the current selection BEFORE the wallet becomes visible, so no call
    // can run on the route saved in the wallet file.
    apply_selection(&mut svc);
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

/// Exports the unified address + VIEWING key only (uivk). Upstream zecnero-wallet
/// exposes no spend-key export (only export_viewing_keys at wallet.rs:588), so
/// spend authority cannot leave the wallet through this API. Passphrase is
/// re-confirmed against the wallet KDF on the Rust side; wrong passphrase fails
/// closed. Present as high-consequence in the UI.
pub async fn wallet_export_bundle(passphrase: String) -> Result<ExportBundle, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return Err("wallet is syncing - wait for it to finish".into());
    }
    let mut guard = WALLET.lock().unwrap();
    let svc = guard.as_mut().ok_or("no wallet open")?;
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
pub async fn wallet_preview_send(
    to: String,
    amount_zmr: String,
    memo: Option<String>,
) -> Result<SendFeePreview, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return Err("wallet is syncing - wait for it to finish".into());
    }
    let amount = parse_zmr(&amount_zmr).map_err(|e| e.to_string())?;
    let mut guard = WALLET.lock().unwrap();
    let svc = guard.as_mut().ok_or("no wallet open")?;
    let p = svc
        .preview_send_shielded(&to, amount, memo.as_deref())
        .map_err(|e| e.to_string())?;
    Ok(SendFeePreview {
        to: p.to,
        amount_zmr: format_zmr(p.amount),
        fee_zmr: format_zmr(p.fee),
        inputs: p.inputs,
        is_sweep: p.is_sweep,
    })
}

/// Current spendable balance as a ZMR string, for the Send Max button.
pub async fn wallet_spendable() -> Result<String, String> {
    if SYNCING.load(Ordering::SeqCst) {
        return Err("wallet is syncing - wait for it to finish".into());
    }
    let mut guard = WALLET.lock().unwrap();
    let svc = guard.as_mut().ok_or("no wallet open")?;
    let b = svc.balance().map_err(|e| e.to_string())?;
    Ok(format_zmr(b.spendable))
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
            let bal = res.map_err(|e| e.to_string())?;
            Ok(WalletBalance {
                spendable_zmr: format_zmr(bal.spendable),
                orchard_zmr: format_zmr(bal.orchard_spendable),
                total_zmr: format_zmr(bal.total),
                coinbase_shield_only_zmr: format_zmr(bal.coinbase_shield_only),
                immature_zmr: format_zmr(bal.immature),
                tip_height: bal.tip_height,
            })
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
            res.map_err(|e| e.to_string())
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
    let joined = tokio::task::spawn_blocking(move || {
        let res = svc.shield().map(|sent| sent.txid);
        (res, svc)
    })
    .await;
    match joined {
        Ok((res, svc_back)) => {
            put_back(svc_back);
            res.map_err(|e| e.to_string())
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

/// Hand the embedded Tor the app-private data directory. Android calls this
/// with path_provider's application support directory before the first start,
/// because the embedded client stores its state path once per process.
/// Desktop ignores it: the external arti binary manages its own directories.
pub fn tor_set_datadir(path: String) -> Result<String, String> {
    #[cfg(target_os = "android")]
    {
        crate::tor_embedded_abi::set_datadir(&path);
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = path;
    }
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
pub fn wallet_export_backup(wallet_passphrase: String, backup_passphrase: String) -> Result<String, String> {
    let guard = WALLET.lock().unwrap();
    let svc = guard.as_ref().ok_or("no wallet open")?;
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
pub fn wallet_verify_passphrase(passphrase: String) -> Result<bool, String> {
    let guard = WALLET.lock().unwrap();
    let svc = guard.as_ref().ok_or("no wallet open")?;
    Ok(svc.wallet.reveal_seed(&passphrase).is_ok())
}
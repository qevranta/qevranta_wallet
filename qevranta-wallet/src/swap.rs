//! Swap providers for the in-app swap feature.
//!
//! Everything here goes **app -> provider directly** over the wallet's SOCKS
//! proxy (the in-process Arti). Nothing is proxied through a Qevranta server:
//! the provider sees the Tor exit, not the user, and we keep no user data.
//!
//! Providers wired:
//! - **Trocador** (aggregator, `https://trocador.app/api/`): one quote fans out
//!   to dozens of partner exchanges; we surface the whole ranked list. It lists
//!   both ZEC variants as separate coins (`zec` / `Mainnet` = transparent,
//!   `ZEC` / `Shielded` = shielded) and XMR, BTC, LTC, BCH, ETH. No ZMR.
//! - **SageSwap** (single provider, `https://sageswap.io/api/v1/`): a small
//!   currency list (XMR, BTC, ETH, LTC, ... - no ZEC yet), so it contributes
//!   offers only where it actually has the pair. It is ranked first when it
//!   does have one.
//!
//! A quote is a *list* of per-provider (and, for Trocador, per-exchange) offers.
//! The screen shows all of them, SageSwap first.

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Result, WalletError};

/// The coin at one end of a swap. ZEC has two variants (Trocador prices them
/// as separate coins); ZMR is the wallet's native coin and is listed even
/// though no provider carries it yet.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum SwapCoin {
    ZecShielded,
    ZecTransparent,
    Zmr,
    Xmr,
    Btc,
    Ltc,
    Bch,
    Eth,
}

impl SwapCoin {
    /// Every coin the swap screen offers, in display order.
    pub const ALL: [SwapCoin; 8] = [
        SwapCoin::ZecShielded,
        SwapCoin::ZecTransparent,
        SwapCoin::Zmr,
        SwapCoin::Xmr,
        SwapCoin::Btc,
        SwapCoin::Ltc,
        SwapCoin::Bch,
        SwapCoin::Eth,
    ];

    /// Stable identifier used by the UI and stored in swap records.
    pub fn key(self) -> &'static str {
        match self {
            SwapCoin::ZecShielded => "zec_shielded",
            SwapCoin::ZecTransparent => "zec_transparent",
            SwapCoin::Zmr => "zmr",
            SwapCoin::Xmr => "xmr",
            SwapCoin::Btc => "btc",
            SwapCoin::Ltc => "ltc",
            SwapCoin::Bch => "bch",
            SwapCoin::Eth => "eth",
        }
    }

    /// Human label for the coin picker.
    pub fn label(self) -> &'static str {
        match self {
            SwapCoin::ZecShielded => "ZEC (shielded)",
            SwapCoin::ZecTransparent => "ZEC (transparent)",
            SwapCoin::Zmr => "ZMR",
            SwapCoin::Xmr => "XMR",
            SwapCoin::Btc => "BTC",
            SwapCoin::Ltc => "LTC",
            SwapCoin::Bch => "BCH",
            SwapCoin::Eth => "ETH",
        }
    }

    /// True when this coin is one the open wallet holds (ZEC or ZMR).
    pub fn is_wallet_coin(self) -> bool {
        matches!(
            self,
            SwapCoin::ZecShielded | SwapCoin::ZecTransparent | SwapCoin::Zmr
        )
    }

    /// Ticker for a provider that advertises ticker + network (Trocador).
    /// Trocador: `zec` on `Mainnet` is the transparent ZEC; `ZEC` on
    /// `Shielded` is the shielded one (case is meaningful there).
    pub fn trocador(self) -> (&'static str, &'static str) {
        match self {
            SwapCoin::ZecShielded => ("ZEC", "Shielded"),
            SwapCoin::ZecTransparent => ("zec", "Mainnet"),
            SwapCoin::Zmr => ("zmr", "Mainnet"),
            SwapCoin::Xmr => ("xmr", "Mainnet"),
            SwapCoin::Btc => ("btc", "Mainnet"),
            SwapCoin::Ltc => ("ltc", "Mainnet"),
            SwapCoin::Bch => ("bch", "Mainnet"),
            SwapCoin::Eth => ("eth", "Mainnet"),
        }
    }

    /// SageSwap `friendlyId`, or None for coins SageSwap does not list.
    pub fn sageswap(self) -> Option<&'static str> {
        match self {
            SwapCoin::ZecShielded | SwapCoin::ZecTransparent | SwapCoin::Zmr => None,
            SwapCoin::Xmr => Some("xmr_mainnet"),
            SwapCoin::Btc => Some("btc_mainnet"),
            SwapCoin::Ltc => Some("ltc_mainnet"),
            SwapCoin::Bch => None,
            SwapCoin::Eth => Some("eth_mainnet"),
        }
    }
}

/// The provider a swap was made with.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SwapProviderKind {
    Trocador,
    SageSwap,
}

impl std::fmt::Display for SwapProviderKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            SwapProviderKind::Trocador => "trocador",
            SwapProviderKind::SageSwap => "sageswap",
        })
    }
}

impl std::str::FromStr for SwapProviderKind {
    type Err = WalletError;
    fn from_str(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "trocador" => Ok(SwapProviderKind::Trocador),
            "sageswap" | "sage" => Ok(SwapProviderKind::SageSwap),
            other => Err(WalletError::SwapProvider(format!(
                "unknown swap provider {other}"
            ))),
        }
    }
}

/// One exchange's offer inside a Trocador quote (the `quotes.quotes[]` array).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ExchangeOffer {
    /// Partner exchange name (e.g. "ETZ", "StealthEx").
    pub exchange: String,
    /// Amount received, decimal string in the to-coin.
    pub amount_to: String,
    /// KYC grade A (no KYC) .. D.
    pub kycrating: String,
    /// Log-retention policy grade A .. D.
    pub logpolicy: String,
    /// Estimated minutes.
    pub eta: Option<u32>,
    /// Spread / waste percent.
    pub waste: Option<f64>,
    /// Guarantee cover percent (Trocador insurance), if given.
    pub insurance: Option<u32>,
    /// Value of amount_to in USD, if given.
    pub amount_to_usd: Option<String>,
}

/// One provider's answer to "quote from -> to for this amount".
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ProviderOffer {
    pub provider: SwapProviderKind,
    /// Coin tickers as given to the provider.
    pub from_coin: SwapCoin,
    pub to_coin: SwapCoin,
    /// Amount the user sends, decimal string in the from-coin.
    pub amount_from: String,
    /// Best amount the user receives, decimal string in the to-coin.
    pub amount_to: String,
    /// Provider quote id (Trocador `trade_id`; SageSwap none).
    pub quote_id: String,
    /// Provider min/max deposit for this pair, when returned.
    pub min: Option<String>,
    pub max: Option<String>,
    /// Seconds until the quote expires, when returned.
    pub valid_for_secs: Option<u64>,
    /// Unix seconds when this offer was fetched (local clock).
    pub fetched_at: u64,
    /// Trocador: the ranked partner-exchange offers (empty for SageSwap).
    pub exchanges: Vec<ExchangeOffer>,
}

/// A ranked list of offers for one (from, to, amount) request: SageSwap first
/// when present, then Trocador's best quote.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SwapQuotes {
    pub from_coin: SwapCoin,
    pub to_coin: SwapCoin,
    pub amount_from: String,
    pub offers: Vec<ProviderOffer>,
    /// Non-fatal per-provider failures (e.g. "sageswap: pair not supported").
    pub notes: Vec<String>,
}

/// A created swap (a deposit address the user pays into).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Swap {
    /// Provider swap / trade id.
    pub id: String,
    pub provider: SwapProviderKind,
    pub from_coin: SwapCoin,
    pub to_coin: SwapCoin,
    pub amount_from: String,
    pub amount_to: String,
    /// Address the user pays to (the provider's deposit address).
    pub deposit_address: String,
    /// Address that receives the converted funds.
    pub payout_address: String,
    /// Wallet refund address, if the provider takes one.
    pub refund_address: Option<String>,
    /// Provider status string ("waiting", "confirming", "exchanging", "finished",
    /// "failed", "refunded", "expired", ...).
    pub status: String,
    /// Unix seconds.
    pub created: u64,
    pub updated: u64,
}

/// Whether a swap status is final (no more status checks needed).
pub fn is_final_status(status: &str) -> bool {
    matches!(
        status.to_ascii_lowercase().as_str(),
        "finished" | "failed" | "expired" | "halted" | "refunded"
    )
}

/// Per-session rate policy for a provider whose rate endpoint is not for polling.
///
/// Trocador's guidance: no live-rate polling, one `new_rate` per quote request,
/// a new quote only when the input changes or the quote expires, and 7-12
/// requests per completed transaction overall. This is a client-side guard, not
/// a server; it only enforces the minimum interval between quotes.
#[derive(Clone, Debug)]
pub struct SwapPolicy {
    /// Minimum seconds between two quote requests.
    pub min_quote_interval_secs: u64,
    /// Seconds after which a quote is considered stale even if the provider did
    /// not give an expiry.
    pub quote_ttl_secs: u64,
}

impl Default for SwapPolicy {
    fn default() -> Self {
        Self {
            min_quote_interval_secs: 10,
            quote_ttl_secs: 60,
        }
    }
}

/// Tracks the last quote so the caller can refuse a too-frequent request.
#[derive(Clone, Debug, Default)]
pub struct SwapThrottle {
    last_quote_at: Option<u64>,
}

impl SwapThrottle {
    pub fn allow_quote(&mut self, now: u64, policy: &SwapPolicy) -> Result<()> {
        if let Some(last) = self.last_quote_at {
            // Saturating: the local clock can go back.
            let elapsed = now.saturating_sub(last);
            if elapsed < policy.min_quote_interval_secs {
                return Err(WalletError::SwapRateLimited(format!(
                    "wait {}s before requesting another quote",
                    policy.min_quote_interval_secs - elapsed
                )));
            }
        }
        self.last_quote_at = Some(now);
        Ok(())
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Builds a provider API URL. Path segments and query values are percent-encoded,
/// so user-supplied values cannot change the path or add parameters.
fn api_url(base: &str, segments: &[&str], query: &[(&str, &str)]) -> Result<String> {
    let mut url = url::Url::parse(base)
        .map_err(|e| WalletError::SwapProvider(format!("bad base URL {base}: {e}")))?;
    url.path_segments_mut()
        .map_err(|_| WalletError::SwapProvider(format!("base URL {base} takes no path")))?
        .pop_if_empty()
        .extend(segments);
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query.iter().copied());
    }
    Ok(url.to_string())
}

/// The provider's value when it sent a non-empty one, else the stored value.
fn or_stored(from_provider: Option<String>, stored: &str) -> String {
    from_provider
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| stored.to_string())
}

// ---------------------------------------------------------------------------
// Embedded provider keys
// ---------------------------------------------------------------------------
//
// The swap keys are compiled in (the app must work without accounts), but they
// are not in the source in the clear: `build.rs` in this crate XOR-obfuscates
// the two keys from `.secrets/` into a generated Rust file that is compiled in
// and rebuilt at decode time. This is obfuscation, not secrecy -- a determined
// reader of the binary can recover them, as with any shipped client key. It is
// the same tradeoff Cake Wallet makes with its Trocador key.
//
// If the generated file is missing (no `.secrets/` at build time), the
// functions return None and the app runs with no embedded key: the user can
// supply their own in Settings.

mod embedded_keys {
    include!(concat!(env!("OUT_DIR"), "/swap_keys.rs"));
}

/// The Trocador API key compiled into the app, or None when none was embedded.
pub fn embedded_trocador_key() -> Option<String> {
    embedded_keys::trocador_key()
}

/// The SageSwap API key compiled into the app, or None when none was embedded.
pub fn embedded_sageswap_key() -> Option<String> {
    embedded_keys::sageswap_key()
}

/// How the provider client reaches the network: a ureq agent with the wallet's
/// SOCKS proxy (the in-process Arti). Swap traffic goes through Tor and never
/// through a Qevranta server.
pub struct SwapClient {
    pub agent: ureq::Agent,
    /// Trocador API key (`api-key` header; env var or settings).
    pub trocador_key: Option<String>,
    /// SageSwap API key (`Authorization: Bearer`).
    pub sageswap_key: Option<String>,
}

impl SwapClient {
    pub fn new(
        socks_proxy_url: Option<&str>,
        trocador_key: Option<String>,
        sageswap_key: Option<String>,
    ) -> Result<Self> {
        let mut b = ureq::AgentBuilder::new().timeout_connect(std::time::Duration::from_secs(15));
        b = b.timeout(std::time::Duration::from_secs(30));
        if let Some(proxy) = socks_proxy_url {
            let p = ureq::Proxy::new(proxy)
                .map_err(|e| WalletError::SwapProvider(format!("bad SOCKS proxy {proxy}: {e}")))?;
            b = b.proxy(p);
        }
        Ok(Self {
            agent: b.build(),
            trocador_key,
            sageswap_key,
        })
    }

    fn get(&self, url: &str, auth: &Auth) -> Result<Value> {
        let mut req = self.agent.get(url);
        req = match auth {
            Auth::Trocador => {
                if let Some(k) = &self.trocador_key {
                    req.set("api-key", k)
                } else {
                    req
                }
            }
            Auth::SageSwap => {
                if let Some(k) = &self.sageswap_key {
                    req.set("Authorization", &format!("Bearer {k}"))
                } else {
                    req
                }
            }
        };
        let resp = req
            .call()
            .map_err(|e| WalletError::SwapProvider(format!("{url}: {e}")))?;
        resp.into_json::<Value>()
            .map_err(|e| WalletError::SwapProvider(format!("{url}: bad JSON: {e}")))
    }

    fn post(&self, url: &str, auth: &Auth, body: &Value) -> Result<Value> {
        let mut req = self.agent.post(url).set("Content-Type", "application/json");
        req = match auth {
            Auth::Trocador => {
                if let Some(k) = &self.trocador_key {
                    req.set("api-key", k)
                } else {
                    req
                }
            }
            Auth::SageSwap => {
                if let Some(k) = &self.sageswap_key {
                    req.set("Authorization", &format!("Bearer {k}"))
                } else {
                    req
                }
            }
        };
        let resp = req
            .send_json(body.clone())
            .map_err(|e| WalletError::SwapProvider(format!("{url}: {e}")))?;
        resp.into_json::<Value>()
            .map_err(|e| WalletError::SwapProvider(format!("{url}: bad JSON: {e}")))
    }
}

enum Auth {
    Trocador,
    SageSwap,
}

/// The provider-agnostic swap interface.
pub trait SwapProvider: Send + Sync {
    fn kind(&self) -> SwapProviderKind;
    /// Ask for a quote. Called only on user request or expiry — never on a timer.
    fn quote(
        &self,
        client: &SwapClient,
        from: SwapCoin,
        to: SwapCoin,
        amount_from: &str,
    ) -> Result<ProviderOffer>;
    /// Create a swap from an offer and the user's payout (+ optional refund)
    /// address, returning the deposit address.
    fn create(
        &self,
        client: &SwapClient,
        offer: &ProviderOffer,
        payout_address: &str,
        refund_address: Option<&str>,
    ) -> Result<Swap>;
    /// Look up the current status of a swap. `swap` is the stored record: the
    /// result starts from it and takes only the fields the provider returned.
    fn status(&self, client: &SwapClient, swap: &Swap) -> Result<Swap>;
}

// ---------------------------------------------------------------------------
// Trocador
// ---------------------------------------------------------------------------

pub struct Trocador;

const TROCADOR_BASE: &str = "https://trocador.app/api/";

impl SwapProvider for Trocador {
    fn kind(&self) -> SwapProviderKind {
        SwapProviderKind::Trocador
    }

    fn quote(
        &self,
        client: &SwapClient,
        from: SwapCoin,
        to: SwapCoin,
        amount_from: &str,
    ) -> Result<ProviderOffer> {
        let (ft, fnw) = from.trocador();
        let (tt, tnw) = to.trocador();
        let url = api_url(
            TROCADOR_BASE,
            &["new_rate"],
            &[
                ("ticker_from", ft),
                ("ticker_to", tt),
                ("network_from", fnw),
                ("network_to", tnw),
                ("amount_from", amount_from),
            ],
        )?;
        let v = client.get(&url, &Auth::Trocador)?;
        if let Some(msg) = v.get("error").and_then(|e| e.as_str()) {
            return Err(WalletError::SwapProvider(format!("trocador: {msg}")));
        }
        let amount_to = v
            .get("amount_to")
            .and_then(json_str)
            .unwrap_or_default();
        let quote_id = v
            .get("trade_id")
            .and_then(json_str)
            .unwrap_or_default();
        let mut exchanges = Vec::new();
        if let Some(arr) = v
            .get("quotes")
            .and_then(|q| q.get("quotes"))
            .and_then(|q| q.as_array())
        {
            for q in arr {
                let Some(exchange) = q.get("provider").and_then(json_str) else {
                    continue;
                };
                exchanges.push(ExchangeOffer {
                    exchange,
                    amount_to: q.get("amount_to").and_then(json_str).unwrap_or_default(),
                    kycrating: q.get("kycrating").and_then(json_str).unwrap_or_default(),
                    logpolicy: q.get("logpolicy").and_then(json_str).unwrap_or_default(),
                    eta: q.get("eta").and_then(|x| x.as_u64()).and_then(|n| u32::try_from(n).ok()),
                    waste: q.get("waste").and_then(|x| x.as_f64()),
                    insurance: q
                        .get("insurance")
                        .and_then(|x| x.as_u64())
                        .and_then(|n| u32::try_from(n).ok()),
                    amount_to_usd: q.get("amount_to_USD").and_then(json_str),
                });
            }
        }
        Ok(ProviderOffer {
            provider: SwapProviderKind::Trocador,
            from_coin: from,
            to_coin: to,
            amount_from: amount_from.to_string(),
            amount_to,
            quote_id,
            min: v
                .get("quotes")
                .and_then(|q| q.get("min_deposit"))
                .and_then(json_str),
            max: v
                .get("quotes")
                .and_then(|q| q.get("max_deposit"))
                .and_then(json_str),
            valid_for_secs: None,
            fetched_at: now_secs(),
            exchanges,
        })
    }

    fn create(
        &self,
        client: &SwapClient,
        offer: &ProviderOffer,
        payout_address: &str,
        refund_address: Option<&str>,
    ) -> Result<Swap> {
        let (ft, fnw) = offer.from_coin.trocador();
        let (tt, tnw) = offer.to_coin.trocador();
        // Trocador: the trade is created from the quote's trade_id; `provider`
        // selects the partner exchange from the quote's ranked list.
        let best_exchange = offer
            .exchanges
            .first()
            .map(|e| e.exchange.clone())
            .unwrap_or_default();
        let body = serde_json::json!({
            "id": offer.quote_id,
            "ticker_from": ft,
            "ticker_to": tt,
            "network_from": fnw,
            "network_to": tnw,
            "amount_from": offer.amount_from,
            "provider": best_exchange,
            "fixed": false,
            "payment": false,
            "address": payout_address,
            "refund": refund_address.unwrap_or("0"),
            "refund_memo": "0",
        });
        let v = client.post(&format!("{TROCADOR_BASE}new_trade"), &Auth::Trocador, &body)?;
        if let Some(msg) = v.get("error").and_then(|e| e.as_str()) {
            return Err(WalletError::SwapProvider(format!("trocador: {msg}")));
        }
        let id = v
            .get("trade_id")
            .and_then(json_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| WalletError::SwapProvider("trocador: no trade id in the answer".into()))?;
        let deposit_address = v
            .get("address_provider")
            .and_then(json_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                WalletError::SwapProvider("trocador: no deposit address in the answer".into())
            })?;
        let now = now_secs();
        Ok(Swap {
            id,
            provider: SwapProviderKind::Trocador,
            from_coin: offer.from_coin,
            to_coin: offer.to_coin,
            amount_from: offer.amount_from.clone(),
            amount_to: v
                .get("amount_to")
                .and_then(json_str)
                .unwrap_or_else(|| offer.amount_to.clone()),
            deposit_address,
            payout_address: payout_address.to_string(),
            refund_address: refund_address.map(|s| s.to_string()),
            status: v
                .get("status")
                .and_then(json_str)
                .unwrap_or_else(|| "waiting".to_string()),
            created: now,
            updated: now,
        })
    }

    fn status(&self, client: &SwapClient, swap: &Swap) -> Result<Swap> {
        let v = client.get(
            &api_url(TROCADOR_BASE, &["trade"], &[("id", swap.id.as_str())])?,
            &Auth::Trocador,
        )?;
        // The trade endpoint answers with an array of one trade.
        let t = v
            .as_array()
            .and_then(|a| a.first().cloned())
            .unwrap_or(v.clone());
        // Coins and creation time come from the stored swap; provider fields the
        // answer omits keep their stored values.
        let mut s = swap.clone();
        s.amount_from = or_stored(t.get("amount_from").and_then(json_str), &swap.amount_from);
        s.amount_to = or_stored(t.get("amount_to").and_then(json_str), &swap.amount_to);
        s.deposit_address =
            or_stored(t.get("address_provider").and_then(json_str), &swap.deposit_address);
        s.payout_address =
            or_stored(t.get("address_user").and_then(json_str), &swap.payout_address);
        s.refund_address = t
            .get("refund_address")
            .and_then(json_str)
            .filter(|r| !r.is_empty())
            .or_else(|| swap.refund_address.clone());
        s.status = or_stored(t.get("status").and_then(json_str), &swap.status);
        s.updated = now_secs();
        Ok(s)
    }
}

// ---------------------------------------------------------------------------
// SageSwap
// ---------------------------------------------------------------------------

pub struct SageSwap;

const SAGESWAP_BASE: &str = "https://sageswap.io/api/v1/";

impl SageSwap {
    /// Quote using SageSwap's friendlyId scheme. Returns Err when either coin
    /// is not listed there (ZEC, BCH, ...) - the caller records a note.
    fn quote_ids(
        &self,
        client: &SwapClient,
        from: SwapCoin,
        to: SwapCoin,
        amount_from: &str,
    ) -> Result<ProviderOffer> {
        let (Some(fid), Some(tid)) = (from.sageswap(), to.sageswap()) else {
            return Err(WalletError::SwapProvider(
                "sageswap: pair not listed".into(),
            ));
        };
        let url = api_url(
            SAGESWAP_BASE,
            &["rate"],
            &[
                ("input_currency", fid),
                ("output_currency", tid),
                ("input_currency_amount", amount_from),
            ],
        )?;
        let v = client.get(&url, &Auth::SageSwap)?;
        let data = v.get("data").unwrap_or(&v);
        let amount_to = data
            .get("outputCurrencyAmount")
            .and_then(json_str)
            .unwrap_or_default();
        Ok(ProviderOffer {
            provider: SwapProviderKind::SageSwap,
            from_coin: from,
            to_coin: to,
            amount_from: amount_from.to_string(),
            amount_to,
            quote_id: String::new(),
            min: None,
            max: None,
            valid_for_secs: None,
            fetched_at: now_secs(),
            exchanges: Vec::new(),
        })
    }
}

impl SwapProvider for SageSwap {
    fn kind(&self) -> SwapProviderKind {
        SwapProviderKind::SageSwap
    }

    fn quote(
        &self,
        client: &SwapClient,
        from: SwapCoin,
        to: SwapCoin,
        amount_from: &str,
    ) -> Result<ProviderOffer> {
        self.quote_ids(client, from, to, amount_from)
    }

    fn create(
        &self,
        client: &SwapClient,
        offer: &ProviderOffer,
        payout_address: &str,
        refund_address: Option<&str>,
    ) -> Result<Swap> {
        let (Some(fid), Some(tid)) = (offer.from_coin.sageswap(), offer.to_coin.sageswap()) else {
            return Err(WalletError::SwapProvider(
                "sageswap: pair not listed".into(),
            ));
        };
        let mut body = serde_json::json!({
            "input_currency": fid,
            "output_currency": tid,
            "input_currency_amount": offer.amount_from,
            "output_currency_address": payout_address,
        });
        if let Some(r) = refund_address {
            body["refund_address"] = serde_json::Value::String(r.to_string());
        }
        let v = client.post(&format!("{SAGESWAP_BASE}transactions"), &Auth::SageSwap, &body)?;
        let data = v.get("data").unwrap_or(&v);
        let id = data
            .get("uuid")
            .and_then(json_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| WalletError::SwapProvider("sageswap: no swap id in the answer".into()))?;
        let deposit_address = data
            .get("inputCurrencyAddress")
            .and_then(json_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                WalletError::SwapProvider("sageswap: no deposit address in the answer".into())
            })?;
        let now = now_secs();
        Ok(Swap {
            id,
            provider: SwapProviderKind::SageSwap,
            from_coin: offer.from_coin,
            to_coin: offer.to_coin,
            amount_from: offer.amount_from.clone(),
            amount_to: offer.amount_to.clone(),
            deposit_address,
            payout_address: payout_address.to_string(),
            refund_address: refund_address.map(|s| s.to_string()),
            status: "waiting".to_string(),
            created: now,
            updated: now,
        })
    }

    fn status(&self, client: &SwapClient, swap: &Swap) -> Result<Swap> {
        let v = client.get(
            &api_url(SAGESWAP_BASE, &["transactions", swap.id.as_str()], &[])?,
            &Auth::SageSwap,
        )?;
        let data = v.get("data").unwrap_or(&v);
        // Amounts, payout and refund addresses are not in this answer: keep the stored ones.
        let mut s = swap.clone();
        s.deposit_address = or_stored(
            data.get("inputCurrencyAddress").and_then(json_str),
            &swap.deposit_address,
        );
        s.status = or_stored(data.get("status").and_then(json_str), &swap.status);
        s.updated = now_secs();
        Ok(s)
    }
}

fn json_str(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Ask every provider for a quote and merge the answers: SageSwap first when
/// it has the pair, then Trocador. Unsupported pairs are recorded as notes.
pub fn quote_all(
    client: &SwapClient,
    from: SwapCoin,
    to: SwapCoin,
    amount_from: &str,
) -> SwapQuotes {
    let mut q = SwapQuotes {
        from_coin: from,
        to_coin: to,
        amount_from: amount_from.to_string(),
        offers: Vec::new(),
        notes: Vec::new(),
    };
    match SageSwap.quote(client, from, to, amount_from) {
        Ok(o) => q.offers.push(o),
        Err(e) => q.notes.push(e.to_string()),
    }
    match Trocador.quote(client, from, to, amount_from) {
        Ok(o) => q.offers.push(o),
        Err(e) => q.notes.push(e.to_string()),
    }
    q
}

/// A provider instance for a kind, to drive the trait from stored records.
pub fn provider_for(kind: SwapProviderKind) -> Box<dyn SwapProvider> {
    match kind {
        SwapProviderKind::Trocador => Box::new(Trocador),
        SwapProviderKind::SageSwap => Box::new(SageSwap),
    }
}

/// The persisted swap records, kept in their OWN encrypted sidecar file next to the
/// wallet file (see [`sidecar_path`]) — not inside the wallet file, so the wallet
/// file holds only wallet data and swap records (provider, swap id, deposit and
/// payout addresses) can never make it larger or harder to parse.
///
/// The sidecar is sealed with the SAME wallet passphrase (Argon2id -> XChaCha20=
/// Poly1305, the wallet file's own format), so it is useless without the wallet
/// passphrase and needs no separate key. If it is missing or damaged the wallet
/// still opens; only the swap history is gone.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct SwapStore {
    #[serde(default)]
    pub swaps: Vec<Swap>,
}

impl SwapStore {
    pub fn upsert(&mut self, s: Swap) {
        if let Some(existing) = self.swaps.iter_mut().find(|x| x.id == s.id) {
            *existing = s;
        } else {
            self.swaps.push(s);
        }
    }

    pub fn get(&self, id: &str) -> Option<&Swap> {
        self.swaps.iter().find(|s| s.id == id)
    }
}

/// The sidecar file that holds the swap records for the wallet at `wallet_path`:
/// `swaps.enc` in the wallet's own directory (`<dir>/swaps.enc`).
///
/// It is a flat name in the wallet's directory rather than derived from the wallet
/// filename: a wallet folder holds one wallet (and its `.lock`), so there is nothing
/// to collide with.
pub fn sidecar_path(wallet_path: &std::path::Path) -> std::path::PathBuf {
    wallet_path
        .parent()
        .map(|d| d.join("swaps.enc"))
        .unwrap_or_else(|| std::path::PathBuf::from("swaps.enc"))
}

/// Load the swap sidecar. A missing file is an empty store; a corrupt or
/// unreadable one is also an empty store (the wallet must still open — the swap
/// history is a convenience, never a key to the funds).
pub fn load_sidecar(
    wallet_path: &std::path::Path,
    passphrase: &str,
) -> SwapStore {
    let path = sidecar_path(wallet_path);
    if !path.exists() {
        return SwapStore::default();
    }
    match crate::storage::read_encrypted_full(&path, passphrase) {
        Ok((_, _, _, pt)) => serde_json::from_slice::<SwapStore>(&pt).unwrap_or_default(),
        Err(_) => SwapStore::default(),
    }
}

/// Load the swap sidecar for a write. A missing file is an empty store; a file that
/// exists but cannot be decrypted or parsed is an error, so the caller never
/// overwrites it with a store that lacks its records.
pub fn try_load_sidecar(
    wallet_path: &std::path::Path,
    passphrase: &str,
) -> crate::error::Result<SwapStore> {
    let path = sidecar_path(wallet_path);
    if !path.exists() {
        return Ok(SwapStore::default());
    }
    let (_, _, _, pt) = crate::storage::read_encrypted_full(&path, passphrase)?;
    serde_json::from_slice::<SwapStore>(&pt).map_err(|e| {
        crate::error::WalletError::CorruptWalletFile(format!("swap sidecar: {e}"))
    })
}

/// Write the swap sidecar, sealed under the wallet's passphrase (same format and
/// KDF as the wallet file). Atomic (temp file + rename), like every other write.
pub fn save_sidecar(
    wallet_path: &std::path::Path,
    coin: crate::params::ZcashCoin,
    network: crate::params::Network,
    passphrase: &str,
    store: &SwapStore,
) -> crate::error::Result<()> {
    let pt = zeroize::Zeroizing::new(
        serde_json::to_vec(store).map_err(|e| crate::error::WalletError::Internal(e.to_string()))?,
    );
    crate::storage::write_encrypted_for(&sidecar_path(wallet_path), coin, network, passphrase, &pt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn final_statuses_are_recognised() {
        for s in ["finished", "failed", "expired", "halted", "refunded"] {
            assert!(is_final_status(s), "{s}");
        }
        for s in ["waiting", "confirming", "exchanging", "unknown"] {
            assert!(!is_final_status(s), "{s}");
        }
    }

    #[test]
    fn throttle_refuses_a_too_soon_quote_and_allows_one_after_the_interval() {
        let policy = SwapPolicy::default();
        let mut t = SwapThrottle::default();
        assert!(t.allow_quote(100, &policy).is_ok());
        assert!(t.allow_quote(105, &policy).is_err());
        assert!(t.allow_quote(100 + policy.min_quote_interval_secs, &policy).is_ok());
    }

    #[test]
    fn provider_kind_round_trips() {
        for k in [SwapProviderKind::Trocador, SwapProviderKind::SageSwap] {
            let s = k.to_string();
            let back: SwapProviderKind = s.parse().unwrap();
            assert_eq!(back, k);
        }
        assert!("bitfinex".parse::<SwapProviderKind>().is_err());
    }

    #[test]
    fn coin_keys_are_unique_and_stable() {
        let mut seen = std::collections::HashSet::new();
        for c in SwapCoin::ALL {
            assert!(seen.insert(c.key()), "duplicate key {}", c.key());
        }
        assert_eq!(SwapCoin::ZecShielded.key(), "zec_shielded");
        assert_eq!(SwapCoin::ZecTransparent.key(), "zec_transparent");
        assert_eq!(SwapCoin::ZecShielded.label(), "ZEC (shielded)");
    }

    #[test]
    fn trocador_and_sageswap_ids_match_what_the_sites_list() {
        // Trocador: two distinct ZEC coins; ZMR not listed (still gives a pair).
        assert_eq!(SwapCoin::ZecShielded.trocador(), ("ZEC", "Shielded"));
        assert_eq!(SwapCoin::ZecTransparent.trocador(), ("zec", "Mainnet"));
        // SageSwap: no ZEC, no ZMR, no BCH; XMR/BTC/LTC/ETH yes.
        assert!(SwapCoin::ZecShielded.sageswap().is_none());
        assert!(SwapCoin::ZecTransparent.sageswap().is_none());
        assert!(SwapCoin::Zmr.sageswap().is_none());
        assert!(SwapCoin::Bch.sageswap().is_none());
        assert_eq!(SwapCoin::Xmr.sageswap(), Some("xmr_mainnet"));
        assert_eq!(SwapCoin::Btc.sageswap(), Some("btc_mainnet"));
        assert_eq!(SwapCoin::Ltc.sageswap(), Some("ltc_mainnet"));
        assert_eq!(SwapCoin::Eth.sageswap(), Some("eth_mainnet"));
    }

    #[test]
    fn wallet_coins_are_zec_and_zmr_only() {
        assert!(SwapCoin::ZecShielded.is_wallet_coin());
        assert!(SwapCoin::ZecTransparent.is_wallet_coin());
        assert!(SwapCoin::Zmr.is_wallet_coin());
        for c in [SwapCoin::Xmr, SwapCoin::Btc, SwapCoin::Ltc, SwapCoin::Bch, SwapCoin::Eth] {
            assert!(!c.is_wallet_coin());
        }
    }

    #[test]
    fn swap_store_upserts_by_id() {
        let mut st = SwapStore::default();
        let s = Swap {
            id: "abc".into(),
            provider: SwapProviderKind::SageSwap,
            from_coin: SwapCoin::Xmr,
            to_coin: SwapCoin::Btc,
            amount_from: "1".into(),
            amount_to: "0.5".into(),
            deposit_address: "d".into(),
            payout_address: "p".into(),
            refund_address: None,
            status: "waiting".into(),
            created: 1,
            updated: 1,
        };
        st.upsert(s.clone());
        let mut s2 = s.clone();
        s2.status = "finished".into();
        st.upsert(s2);
        assert_eq!(st.swaps.len(), 1);
        assert_eq!(st.get("abc").unwrap().status, "finished");
    }
}

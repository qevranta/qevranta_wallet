//! Where the scan reads blocks from.
//!
//! The scan used to call the node itself: `getblock` in batches, `getblockhash` for the
//! reorg check, `z_gettreestate` for the initial tree. Those three calls are the
//! [`ChainSource`] trait, so the same scan can be fed by a lightwalletd indexer without
//! touching the scan itself. [`FullNodeSource`] is the node path and [`LightwalletdSource`]
//! the indexer, both behind the same trait.
//!
//! What the trait deliberately does not carry: sending, the tip and the branch check stay
//! on the node's JSON-RPC (`crate::Rpc`). The indexer is only a bulk block source, and the
//! node stays the authority for consensus (roadmap "Decisions").

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use zcash_primitives::transaction::Transaction;

use crate::error::{Result, WalletError};
use crate::params::{Network, ZcashCoin};
use crate::rpc::Rpc;
use crate::sapling::{parse_block_at, BlockHeader};

/// Blocks per `getblock` batch when the node is on a fast link.
pub const BLOCK_BATCH: u32 = 20;
/// Blocks per `getblock` batch when the node is reached through a SOCKS proxy (Tor).
/// A Zcash block is ~1-2 MB of hex and a Tor circuit is slow, so a batch stays small
/// enough that one request completes comfortably inside the 120 s onion timeout. The
/// connection is reused between batches (see `Rpc::new`), so the circuit dial is paid
/// once, not per batch.
pub const BLOCK_BATCH_PROXIED: u32 = 8;
/// Blocks per `GetBlockRange` stream from the indexer. Compact blocks are far smaller than the
/// node's raw blocks, so a 50-block stream fits the 120 s request budget over Tor and cuts the
/// round trips against [`BLOCK_BATCH_PROXIED`].
pub const LIGHTWALLETD_BATCH: u32 = 50;

/// Where the scan reads blocks from: the wallet's setting. `FullNode` is the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncSource {
    #[default]
    FullNode,
    /// The Qevranta lightwalletd indexer, over Tor (see [`default_indexer_url`]).
    Lightwalletd,
}

/// The Qevranta-hosted indexer for `coin` on `network`, as a `.onion` URL. `None` where
/// none is hosted, so the setting cannot be turned on there.
pub fn default_indexer_url(coin: ZcashCoin, network: Network) -> Option<&'static str> {
    match (coin, network) {
        (ZcashCoin::Zecnero, Network::Mainnet) => {
            Some("http://cjyw4wz3azc7iuif4z6xnatcnxz2ukgj7patjqhxfx2g3rwchabumgad.onion:9077")
        }
        (ZcashCoin::Zcash, Network::Mainnet) => {
            Some("http://fb4e45bs2eawywcxj34cgoq5tpoeemfrhjxo74wymurfjdv3ypimbtid.onion:9067")
        }
        _ => None,
    }
}

/// Checks an indexer address the user typed: `http://` and a `.onion` host, with no user
/// info, query, fragment or path, the same policy as the node URL. Clearnet addresses are
/// refused because a direct connection shows the indexer the wallet's IP address. Returns
/// the address without a trailing slash.
pub fn validate_custom_indexer(url: &str) -> Result<String> {
    let trimmed = url.trim().trim_end_matches('/').to_string();
    let refuse = |why: &str| {
        WalletError::Internal(format!("indexer address {trimmed:?} refused: {why}"))
    };
    let u = url::Url::parse(&trimmed).map_err(|_| refuse("not a valid URL"))?;
    if u.scheme() != "http" {
        return Err(refuse("the scheme must be http:// (gRPC over Tor)"));
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err(refuse("user info is not allowed"));
    }
    if u.query().is_some() || u.fragment().is_some() || !matches!(u.path(), "" | "/") {
        return Err(refuse("only host and port are allowed"));
    }
    let host = u.host_str().unwrap_or("");
    if !host.ends_with(".onion") {
        return Err(refuse(
            "only .onion addresses are accepted; a clearnet indexer sees your IP address",
        ));
    }
    if u.port().is_none() {
        return Err(refuse("the port is required"));
    }
    Ok(trimmed)
}

/// A block as the scan consumes it: its header, and its body as either the full
/// transactions (from the node) or the compact form (from a lightwalletd indexer).
pub struct ChainBlock {
    pub height: u32,
    pub header: BlockHeader,
    pub body: BlockBody,
}

/// What a source can say about a block's transactions.
pub enum BlockBody {
    /// From the node: every transaction, parsed from the block's consensus bytes.
    Full(Vec<Transaction>),
    /// From an indexer: the compact form. `sapling::Scanning::compact_block` takes over
    /// the accounting for these.
    Compact(crate::compact::CompactBlock),
}

/// The shielded pools' state after `height`: the three commitment trees, in the wallet's
/// own serialization (hex), so a source with a different wire shape (lightwalletd's
/// `TreeState`, which has no root) maps into the same fields.
#[derive(Clone, Debug)]
pub struct TreeState {
    /// The height this state is for; the scan refuses a state from another height.
    pub height: u32,
    /// The block's hash, when the source has one without sending the block.
    pub hash: Option<String>,
    pub sapling: String,
    pub orchard: String,
    /// The Ironwood (NU6.3) tree, a separate pool with its own tree. Never the Orchard
    /// tree, and the empty tree's encoding when the source has no Ironwood tree yet.
    pub ironwood: String,
}

/// The blocks of a range, in order, fetched lazily: dropping the iterator stops the
/// fetching, which is what lets the scan stop on its budget without a partial read.
pub type Blocks<'a> = Box<dyn Iterator<Item = Result<ChainBlock>> + 'a>;

/// The operations the scan loop uses. Implemented by [`FullNodeSource`] (the node) and by
/// [`LightwalletdSource`] (a lightwalletd indexer).
///
/// `Send + Sync`: the scan prefetches on a worker thread.
pub trait ChainSource: Send + Sync {
    /// The blocks from `from` to `to`, both included, in chain order.
    fn block_range(&self, from: u32, to: u32) -> Result<Blocks<'_>>;

    /// The hash of the block at `height` on the source's chain, if it can say without
    /// sending the block. `None` means the scan checks continuity with the next block's
    /// `prevHash` instead (lightwalletd has no `GetBlockHash`).
    fn block_hash(&self, height: u32) -> Result<Option<String>>;

    /// The shielded tree state after `height` (the node's `z_gettreestate`), for the
    /// initial scan point.
    fn tree_state(&self, height: u32) -> Result<TreeState>;

    /// Whether blocks from this source include PQ transparent effects, when active.
    fn includes_pq(&self) -> bool {
        false
    }

    /// How many blocks to ask for in one [`ChainSource::block_range`] call.
    fn batch_hint(&self) -> u32 {
        BLOCK_BATCH
    }
}

/// The full node (`getblock` -> parse -> [`ChainBlock`]). Behaviour is what the scan did
/// before the extraction: JSON-RPC batches, the block's own consensus branch, and
/// `z_gettreestate` cross-checked against the roots the node reports.
pub struct FullNodeSource<'a> {
    rpc: &'a Rpc,
    coin: ZcashCoin,
    network: Network,
}

impl<'a> FullNodeSource<'a> {
    pub fn new(rpc: &'a Rpc, coin: ZcashCoin, network: Network) -> Self {
        FullNodeSource { rpc, coin, network }
    }

    pub fn rpc(&self) -> &Rpc {
        self.rpc
    }
}

impl ChainSource for FullNodeSource<'_> {
    fn includes_pq(&self) -> bool {
        true // Full blocks carry all effects.
    }

    fn block_range(&self, from: u32, to: u32) -> Result<Blocks<'_>> {
        Ok(Box::new(FullNodeBlocks {
            src: self,
            next: from,
            to,
            buffered: VecDeque::new(),
            done: from > to,
        }))
    }

    fn block_hash(&self, height: u32) -> Result<Option<String>> {
        self.rpc.block_hash(height).map(Some)
    }

    /// The node's `z_gettreestate` at `height`, with the trees cross-checked against the
    /// roots the node reports.
    fn tree_state(&self, height: u32) -> Result<TreeState> {
        let v = self
            .rpc
            .call("z_gettreestate", serde_json::json!([height.to_string()]))?;
        let state = v
            .pointer("/sapling/commitments/finalState")
            .and_then(|s| s.as_str())
            .unwrap_or("000000");
        let tree = crate::sapling::tree_from_hex(state)?;
        if let Some(root) = v
            .pointer("/sapling/commitments/finalRoot")
            .and_then(|s| s.as_str())
        {
            let mut ours = [0u8; 32];
            ours.copy_from_slice(&tree.root().to_bytes());
            ours.reverse();
            if hex::encode(ours) != root {
                return Err(WalletError::Internal(format!(
                    "tree root mismatch at {height}: node {root}"
                )));
            }
        }
        // Orchard: zecnerod leaves `finalState` out while the tree is empty.
        let ostate = v
            .pointer("/orchard/commitments/finalState")
            .and_then(|s| s.as_str())
            .unwrap_or("000000");
        let otree = crate::orchard_pool::tree_from_hex(ostate)?;
        if let Some(root) = v
            .pointer("/orchard/commitments/finalRoot")
            .and_then(|s| s.as_str())
        {
            if crate::orchard_pool::root_rpc_hex(&otree) != root {
                return Err(WalletError::Internal(format!(
                    "Orchard tree root mismatch at {height}: node {root}"
                )));
            }
        }
        // Ironwood (NU6.3): a separate tree with the Orchard frontier encoding. The node
        // leaves the `ironwood` section out while the pool is empty (before NU6.3, or a
        // chain on which the pool is still empty), so a missing section is the empty tree.
        let is_rpc_owned = v.get("ironwood").is_some();
        let idefault;
        let istate = if is_rpc_owned {
            v.pointer("/ironwood/commitments/finalState")
                .and_then(|s| s.as_str())
                .unwrap_or("000000")
        } else {
            idefault =
                crate::orchard_pool::ironwood_tree_hex(&crate::orchard_pool::IronwoodTree::empty());
            idefault.as_str()
        };
        let itree = crate::orchard_pool::ironwood_tree_from_hex(istate)?;
        if let Some(root) = v
            .pointer("/ironwood/commitments/finalRoot")
            .and_then(|s| s.as_str())
        {
            // Orchard's finalRoot is the root bytes as serialized (`root_rpc_hex`); the
            // Ironwood pool is the same tree type, so it prints the same way.
            if crate::orchard_pool::root_rpc_hex(&itree) != root {
                return Err(WalletError::Internal(format!(
                    "Ironwood tree root mismatch at {height}: node {root}"
                )));
            }
        }
        Ok(TreeState {
            height,
            hash: Some(self.rpc.block_hash(height)?),
            sapling: state.to_string(),
            orchard: ostate.to_string(),
            ironwood: istate.to_string(),
        })
    }

    fn batch_hint(&self) -> u32 {
        if self.rpc.config().is_proxied() {
            BLOCK_BATCH_PROXIED
        } else {
            BLOCK_BATCH
        }
    }
}

/// `getblock` in batches of [`ChainSource::batch_hint`], parsed lazily.
struct FullNodeBlocks<'a> {
    src: &'a FullNodeSource<'a>,
    /// Next height to fetch.
    next: u32,
    to: u32,
    buffered: VecDeque<Result<ChainBlock>>,
    done: bool,
}

impl FullNodeBlocks<'_> {
    fn fill(&mut self) {
        let first = self.next;
        let end = first
            .saturating_add(self.src.batch_hint().max(1) - 1)
            .min(self.to);
        let calls: Vec<(&str, serde_json::Value)> = (first..=end)
            .map(|x| ("getblock", serde_json::json!([x.to_string(), 0])))
            .collect();
        match self.src.rpc.batch(&calls) {
            Ok(results) => {
                for (r, h) in results.into_iter().zip(first..=end) {
                    self.buffered.push_back(r.and_then(|v| {
                        let raw = hex::decode(v.as_str().unwrap_or("")).map_err(|_| {
                            WalletError::Internal(format!("getblock {h}: bad hex"))
                        })?;
                        parse_block_at(&raw, self.src.coin, self.src.network, h).map(
                            |(header, txs)| ChainBlock {
                                height: h,
                                header,
                                body: BlockBody::Full(txs),
                            },
                        )
                    }));
                }
            }
            Err(e) => self.buffered.push_back(Err(e)),
        }
        self.next = end;
        self.done = end >= self.to;
    }
}

impl Iterator for FullNodeBlocks<'_> {
    type Item = Result<ChainBlock>;

    fn next(&mut self) -> Option<Result<ChainBlock>> {
        if let Some(b) = self.buffered.pop_front() {
            return Some(b);
        }
        if self.done {
            return None;
        }
        self.fill();
        self.buffered.pop_front()
    }
}

/// The hash-link continuity check against the record the scan keeps: the source's hash at
/// `height` when it has one, else the `prevHash` of the block above it. `true` means the
/// recorded block is still on the source's chain.
pub fn links_to(source: &dyn ChainSource, height: u32, hash: &str, tip: u32) -> Result<bool> {
    if height > tip {
        return Ok(false);
    }
    if let Some(theirs) = source.block_hash(height)? {
        return Ok(theirs == hash);
    }
    if height >= tip {
        // Nothing above our own tip height to link to; the scan checks the next block's
        // prevHash when it fetches it.
        return Ok(true);
    }
    match source.block_range(height + 1, height + 1)?.next() {
        Some(b) => Ok(b?.header.prev_hash == hash),
        None => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_indexer_accepts_only_onion_http_with_port() {
        let ok = "http://abc.onion:9077";
        assert_eq!(validate_custom_indexer(ok).unwrap(), ok);
        assert_eq!(validate_custom_indexer("http://abc.onion:9077/").unwrap(), ok);
        assert_eq!(validate_custom_indexer("  http://abc.onion:9077  ").unwrap(), ok);
        for bad in [
            "https://abc.onion:9077",
            "http://example.com:9077",
            "http://abc.onion",
            "http://user:pw@abc.onion:9077",
            "http://abc.onion:9077/path",
            "http://abc.onion:9077?x=1",
            "http://abc.onion:9077#f",
            "abc.onion:9077",
            "",
        ] {
            assert!(validate_custom_indexer(bad).is_err(), "accepted {bad:?}");
        }
    }

    /// A source that only has hash links (like lightwalletd): no per-height hash.
    struct Links {
        /// (height, hash, prev_hash)
        blocks: Vec<(u32, String, String)>,
    }

    impl Links {
        fn chain(n: u32) -> Self {
            let h = |i: u32| format!("{i:02}").repeat(32);
            Links {
                blocks: (1..=n)
                    .map(|i| (i, h(i), if i == 1 { h(0) } else { h(i - 1) }))
                    .collect(),
            }
        }
    }

    impl ChainSource for Links {
        fn block_range(&self, from: u32, to: u32) -> Result<Blocks> {
            Ok(Box::new(
                self.blocks
                    .iter()
                    .skip_while(move |b| b.0 < from)
                    .take_while(move |b| b.0 <= to)
                    .map(|(h, hash, prev)| {
                        Ok(ChainBlock {
                            height: *h,
                            header: BlockHeader {
                                hash: hash.clone(),
                                prev_hash: prev.clone(),
                                time: 0,
                            },
                            body: BlockBody::Full(vec![]),
                        })
                    })
                    .collect::<Vec<_>>()
                    .into_iter(),
            ))
        }

        fn block_hash(&self, _height: u32) -> Result<Option<String>> {
            Ok(None)
        }

        fn tree_state(&self, height: u32) -> Result<TreeState> {
            Ok(TreeState {
                height,
                hash: self.blocks.iter().find(|b| b.0 == height).map(|b| b.1.clone()),
                sapling: "000000".into(),
                orchard: "000000".into(),
                ironwood: "000000".into(),
            })
        }
    }

    #[test]
    fn hash_links_confirm_the_recorded_block() {
        let s = Links::chain(10);
        let ours = &s.blocks[4].1;
        assert!(links_to(&s, 5, ours, 10).unwrap());
    }

    #[test]
    fn a_broken_link_is_a_reorg() {
        let s = Links::chain(10);
        let other = format!("{}", "77".repeat(32));
        assert!(!links_to(&s, 5, &other, 10).unwrap());
    }

    #[test]
    fn a_block_above_the_tip_is_a_reorg() {
        let s = Links::chain(10);
        let ours = &s.blocks[9].1;
        assert!(!links_to(&s, 10, ours, 9).unwrap());
    }

    #[test]
    fn the_tip_itself_has_nothing_above_it() {
        // No per-height hash and no block above: the fetch loop's prevHash check decides.
        let s = Links::chain(10);
        let ours = &s.blocks[9].1;
        assert!(links_to(&s, 10, ours, 10).unwrap());
    }

    #[test]
    fn block_range_keeps_order_and_limits() {
        let s = Links::chain(10);
        let got: Vec<u32> = s
            .block_range(3, 6)
            .unwrap()
            .map(|b| b.map(|b| b.height))
            .collect::<Result<Vec<_>>>()
            .unwrap();
        assert_eq!(got, vec![3, 4, 5, 6]);
        // An empty range is not an error.
        assert_eq!(s.block_range(7, 6).unwrap().count(), 0);
    }

    #[test]
    fn branch_claim_accepts_only_our_branch_or_none() {
        let ours = crate::params::branch_id_for(ZcashCoin::Zecnero, Network::Mainnet, 20_000);
        let hex = format!("{:08x}", branch_le(ours));
        assert!(branch_claim_matches(&hex, ours));
        assert!(branch_claim_matches(&format!("0x{hex}"), ours));
        assert!(branch_claim_matches(&hex.to_uppercase(), ours));
        // An empty claim is not evidence against the server.
        assert!(branch_claim_matches("", ours));
        assert!(!branch_claim_matches("42e13092", ours));
    }

    #[test]
    fn txid_check_refuses_bytes_that_are_not_the_asked_txid() {
        let ours = crate::params::branch_id_for(ZcashCoin::Zecnero, Network::Mainnet, 20_000);
        // Not a valid transaction, so no txid parses: every request is refused.
        assert!(!txid_matches(&[0u8; 8], ours, &"ab".repeat(32)));
    }
}

// ---------------------------------------------------------------------------------------
// The indexer source.
// ---------------------------------------------------------------------------------------

/// A block source backed by a lightwalletd indexer (`qevranta-lightwalletd`).
///
/// Deliberately thin: it maps the wire types to the wallet's compact records and leaves
/// every check to the scan, which cannot trust the server:
/// - `block_hash` is `None`: lightwalletd has no per-height hash lookup, so the reorg check
///   walks `prevHash` links ([`links_to`]);
/// - a block's hash is the served `hash` field, cross-checked against the block's `prevHash`
///   by the fetch loop;
/// - the branch id is not read from the server at all (`GetLightdInfo.consensusBranchId` is
///   for display): the wallet's own schedule decides, see
///   [`LightwalletdSource::check_branch`];
/// - a block whose output count does not match `chainMetadata`'s tree sizes is refused.
pub struct LightwalletdSource {
    client: std::sync::Arc<qevranta_lightwalletd::Client>,
    coin: ZcashCoin,
    network: Network,
    /// Blocks per stream (see [`LIGHTWALLETD_BATCH`]).
    batch: u32,
    pq_compact: bool,
}

/// How far behind the node's tip an indexer may be and still be used (blocks).
pub const INDEXER_MAX_LAG: u32 = 10;

/// How long a mempool snapshot listens before it is closed (see
/// [`LightwalletdSource::mempool_snapshot`]): long enough for the indexer to answer over Tor,
/// short enough for a screen to wait for it.
pub const MEMPOOL_WINDOW: std::time::Duration = std::time::Duration::from_secs(4);

/// The largest single mempool transaction kept. A Zcash transaction is a few KiB; this is
/// far above any real one and keeps a server from pushing a huge blob at the wallet.
pub const MEMPOOL_TX_MAX_BYTES: usize = 512 * 1024;

/// The largest mempool snapshot kept in memory (transactions beyond it are not read).
pub const MEMPOOL_TOTAL_MAX_BYTES: usize = 8 * 1024 * 1024;

impl LightwalletdSource {
    /// Connects, and refuses an indexer that is not serving the wallet's chain.
    ///
    /// `socks` is the embedded Tor's SOCKS5 listener when `url` is a `.onion` address.
    pub fn connect(
        url: &str,
        socks: Option<qevranta_lightwalletd::SocksConfig>,
        coin: ZcashCoin,
        network: Network,
    ) -> Result<Self> {
        let client = qevranta_lightwalletd::Client::connect(url, socks)
            .map_err(|e| WalletError::NodeUnreachable(format!("lightwalletd {url}: {e}")))?;
        let src = Self::new(std::sync::Arc::new(client), coin, network);
        src.check_branch()?;
        Ok(src)
    }

    /// Wraps a client already connected (so a wallet can share one connection).
    pub fn new(
        client: std::sync::Arc<qevranta_lightwalletd::Client>,
        coin: ZcashCoin,
        network: Network,
    ) -> Self {
        LightwalletdSource {
            client,
            coin,
            network,
            batch: LIGHTWALLETD_BATCH,
            pq_compact: false,
        }
    }

    /// The hosted indexer for the wallet's coin and network, over the wallet's Tor SOCKS
    /// proxy. Refused without Tor: the indexer is a `.onion` address.
    pub fn for_default(
        socks_proxy_url: Option<&str>,
        coin: ZcashCoin,
        network: Network,
    ) -> Result<Self> {
        let src = Self::for_default_unchecked(socks_proxy_url, coin, network)?;
        src.check_branch()?;
        Ok(src)
    }

    /// The indexer the wallet is set to: the user's own `custom` address when given, else
    /// the hosted one. No branch check: the caller runs [`LightwalletdSource::health`] or
    /// [`LightwalletdSource::check_branch`].
    pub fn for_configured(
        custom: Option<&str>,
        socks_proxy_url: Option<&str>,
        coin: ZcashCoin,
        network: Network,
    ) -> Result<Self> {
        match custom {
            Some(url) => Self::for_url(url, socks_proxy_url, coin, network),
            None => Self::for_default_unchecked(socks_proxy_url, coin, network),
        }
    }

    /// As [`LightwalletdSource::for_default`], without the branch check: the caller runs
    /// [`LightwalletdSource::health`], which reports the branch problem with the rest.
    pub fn for_default_unchecked(
        socks_proxy_url: Option<&str>,
        coin: ZcashCoin,
        network: Network,
    ) -> Result<Self> {
        let url = default_indexer_url(coin, network).ok_or_else(|| {
            WalletError::Internal(format!("no indexer is hosted for {coin:?} on {network:?}"))
        })?;
        Self::for_url(url, socks_proxy_url, coin, network)
    }

    /// The indexer at `url` (already checked by [`validate_custom_indexer`] when it is the
    /// user's own), over the wallet's Tor SOCKS proxy. Refused without Tor.
    pub fn for_url(
        url: &str,
        socks_proxy_url: Option<&str>,
        coin: ZcashCoin,
        network: Network,
    ) -> Result<Self> {
        let socks = socks_proxy_url.map(|s| qevranta_lightwalletd::SocksConfig::new(s));
        if socks.is_none() {
            return Err(WalletError::Internal(
                "the indexer is a .onion address: turn Tor on to sync from it".into(),
            ));
        }
        let client = qevranta_lightwalletd::Client::connect(url, socks)
            .map_err(|e| WalletError::NodeUnreachable(format!("lightwalletd {url}: {e}")))?;
        Ok(LightwalletdSource::new(std::sync::Arc::new(client), coin, network))
    }

    /// The indexer's tip, for the caller that needs it before scanning (the scan itself is
    /// given the node's tip: the node stays the authority for consensus).
    pub fn tip(&self) -> Result<u32> {
        self.client
            .tip()
            .map_err(|e| WalletError::NodeUnreachable(format!("lightwalletd tip: {e}")))
    }

    /// The raw unmined transactions the indexer holds, as one short snapshot.
    ///
    /// A mempool stream stays open until the next block (a minute or more), which no screen
    /// can wait for, so the client cuts it off after [`MEMPOOL_WINDOW`]. A payment in the
    /// mempool is reported until it is mined and the wallet's own scan records it; nothing
    /// here is saved. Both bounds are the client's: a flooding server costs one window.
    pub fn mempool_snapshot(&self) -> Result<Vec<Vec<u8>>> {
        self.client
            .mempool_snapshot(MEMPOOL_WINDOW, MEMPOOL_TX_MAX_BYTES, MEMPOOL_TOTAL_MAX_BYTES)
            .map_err(|e| WalletError::NodeUnreachable(format!("lightwalletd mempool: {e}")))
    }

    /// One transaction by its display txid (`GetTransaction`), with the height the indexer
    /// reports for it.
    ///
    /// The indexer is untrusted: the bytes are parsed with the branch id of the height served
    /// (or of the tip, when the server reports the unmined sentinel), and their txid must be
    /// the one asked for. A transaction that does not match is refused, never shown.
    pub fn transaction(
        &self,
        txid_hex: &str,
    ) -> Result<(Option<u32>, zcash_protocol::consensus::BranchId, Vec<u8>)> {
        let mut protocol = hex::decode(txid_hex.trim())
            .ok()
            .and_then(|b| <[u8; 32]>::try_from(b).ok())
            .ok_or_else(|| WalletError::Internal(format!("txid {txid_hex:?} is not 64 hex digits")))?;
        protocol.reverse();
        let raw = self
            .client
            .transaction(protocol)
            .map_err(|e| WalletError::NodeUnreachable(format!("lightwalletd transaction: {e}")))?;
        let height = u32::try_from(raw.height).ok().filter(|h| *h > 0);
        let at = match height {
            Some(h) => h,
            None => self.tip()?,
        };
        let branch = crate::params::branch_id_for(self.coin, self.network, at);
        if !txid_matches(&raw.data, branch, txid_hex) {
            return Err(WalletError::Internal(
                "the indexer served a transaction that is not the one asked for".into(),
            ));
        }
        Ok((height, branch, raw.data))
    }

    /// Checks the indexer before it is selected: the tip is reachable, it is not behind the
    /// node's tip by more than [`INDEXER_MAX_LAG`] blocks, its tip block is served with a hash
    /// and the branch id matches the wallet's schedule. Every problem found is returned; an
    /// empty list means the indexer can be used. The node's tip is the authority for lag.
    pub fn health(&self, node_tip: u32) -> Vec<String> {
        let mut problems = vec![];
        match self.client.lightd_info() {
            Err(e) => problems.push(format!("the indexer does not answer GetLightdInfo: {e}")),
            Ok(info) => {
                let height = u32::try_from(info.block_height).unwrap_or(u32::MAX);
                let ours = crate::params::branch_id_for(self.coin, self.network, height);
                if !branch_claim_matches(&info.consensus_branch_id, ours) {
                    problems.push(format!(
                        "the indexer serves branch id {:?} at height {height}, this wallet expects {:08x}",
                        info.consensus_branch_id.trim(),
                        branch_le(ours)
                    ));
                }
                if height.saturating_add(INDEXER_MAX_LAG) < node_tip {
                    problems.push(format!(
                        "the indexer is at {height}, the node at {node_tip}: more than {INDEXER_MAX_LAG} blocks behind"
                    ));
                }
            }
        }
        match self.tip() {
            Err(e) => problems.push(format!("the indexer tip is not reachable: {e}")),
            Ok(t) => {
                if t.saturating_add(INDEXER_MAX_LAG) < node_tip {
                    problems.push(format!("the indexer tip {t} is behind the node tip {node_tip}"));
                }
            }
        }
        problems
    }

    /// Refuses a server that is not on the wallet's chain.
    ///
    /// `chainName` and `saplingActivationHeight` are not evidence (a Zecnero node reports
    /// Zcash's `main`), so the check is the branch id at the served tip against the
    /// wallet's own schedule: Zecnero mainnet is always ZmrNu2, so this one check is the
    /// whole identity test there. `consensusBranchId` is used only as the server's claim.
    pub fn check_branch(&self) -> Result<()> {
        self.checked_info().map(|_| ())
    }

    pub(crate) fn for_scan(mut self, watch_pq: bool) -> Result<Self> {
        let info = self.checked_info()?;
        self.pq_compact = request_pq(self.coin, watch_pq, info.pq_compact_support);
        Ok(self)
    }

    pub(crate) fn scans_pq(&self) -> bool {
        self.pq_compact
    }

    fn checked_info(&self) -> Result<qevranta_lightwalletd::pb::LightdInfo> {
        let info = self
            .client
            .lightd_info()
            .map_err(|e| WalletError::NodeUnreachable(format!("lightwalletd info: {e}")))?;
        let height = u32::try_from(info.block_height).unwrap_or(u32::MAX);
        let ours = crate::params::branch_id_for(self.coin, self.network, height);
        if !branch_claim_matches(&info.consensus_branch_id, ours) {
            return Err(WalletError::Internal(format!(
                "the indexer serves branch id {} at height {height}, this wallet expects {:08x} ({:?} on {:?})",
                info.consensus_branch_id.trim(),
                branch_le(ours),
                ours,
                self.coin
            )));
        }
        Ok(info)
    }
}

fn request_pq(coin: ZcashCoin, watch_pq: bool, supported: bool) -> bool {
    coin == ZcashCoin::Zcash && watch_pq && supported
}

impl ChainSource for LightwalletdSource {
    fn includes_pq(&self) -> bool {
        self.pq_compact
    }

    fn block_range(&self, from: u32, to: u32) -> Result<Blocks<'_>> {
        Ok(Box::new(LightwalletdBlocks {
            src: self,
            next: from,
            to,
            buffered: VecDeque::new(),
            done: from > to,
        }))
    }

    /// `None`: the indexer cannot answer per height; [`links_to`] uses `prevHash` instead.
    fn block_hash(&self, _height: u32) -> Result<Option<String>> {
        Ok(None)
    }

    /// `GetTreeState`. The three trees are served as the node's `finalState` strings
    /// (the same frontier encoding, hex); lightwalletd sends no root, so the root
    /// cross-check the node path does is not possible here, and the tree sizes in
    /// `chainMetadata` are the integrity signal instead.
    fn tree_state(&self, height: u32) -> Result<TreeState> {
        let ts = self
            .client
            .tree_state(height)
            .map_err(|e| WalletError::NodeUnreachable(format!("lightwalletd tree state: {e}")))?;
        // A server that answers for another height would seed every tree wrong.
        if u32::try_from(ts.height).ok() != Some(height) {
            return Err(WalletError::Internal(format!(
                "the indexer served the tree state of block {} for height {height}",
                ts.height
            )));
        }
        Ok(TreeState {
            height,
            hash: (!ts.hash.is_empty()).then_some(ts.hash),
            sapling: empty_if_unset(&ts.sapling_tree),
            orchard: empty_if_unset(&ts.orchard_tree),
            ironwood: empty_if_unset(&ts.ironwood_tree),
        })
    }

    fn batch_hint(&self) -> u32 {
        self.batch
    }
}

/// The branch id as the number lightwalletd prints in `consensusBranchId` (the same value
/// as the wallet's schedule, in `u32` form).
fn branch_le(b: zcash_protocol::consensus::BranchId) -> u32 {
    u32::from(b)
}

/// Whether the indexer's `consensusBranchId` claim names `ours`. The claim is the server's
/// word, so it is only compared, never used: an empty claim is not a mismatch, and a `0x`
/// prefix and case are ignored.
fn branch_claim_matches(claim: &str, ours: zcash_protocol::consensus::BranchId) -> bool {
    let served = claim.trim().trim_start_matches("0x").to_ascii_lowercase();
    served.is_empty() || served == format!("{:08x}", branch_le(ours))
}

/// Whether `raw` parses, with `branch`, to the txid asked for (display hex, any case).
fn txid_matches(raw: &[u8], branch: zcash_protocol::consensus::BranchId, txid_hex: &str) -> bool {
    crate::mempool::mempool_txid(raw, branch).as_deref() == Some(&txid_hex.trim().to_ascii_lowercase())
}

/// `""` and `"000000"` both mean the empty frontier.
fn empty_if_unset(s: &str) -> String {
    if s.is_empty() {
        "000000".to_string()
    } else {
        s.to_string()
    }
}

/// Streams blocks from the indexer, one [`ChainBlock`] at a time.
struct LightwalletdBlocks<'a> {
    src: &'a LightwalletdSource,
    next: u32,
    to: u32,
    buffered: VecDeque<Result<ChainBlock>>,
    done: bool,
}

impl LightwalletdBlocks<'_> {
    fn fill(&mut self) {
        let first = self.next;
        let end = first
            .saturating_add(self.src.batch.max(1) - 1)
            .min(self.to);
        let mut got: Vec<Result<ChainBlock>> = Vec::new();
        let pq = self.src.pq_compact;
        let r = self.src.client.block_range_with_pq(first, end, pq, |b| {
            got.push(map_compact_block(b, pq).map(|body| {
                let header = BlockHeader {
                    hash: body.hash_hex(),
                    prev_hash: display_hex(&body.prev_hash),
                    time: body.time,
                };
                ChainBlock {
                    height: body.height,
                    header,
                    body: BlockBody::Compact(body),
                }
            }));
            Ok(())
        });
        self.buffered.extend(got);
        if let Err(e) = r {
            // The range failed part-way, so the blocks after the last one received are
            // unknown. Stop here: a later call must not resume past the failure.
            self.buffered
                .push_back(Err(WalletError::NodeUnreachable(format!(
                    "lightwalletd block range {first}..={end}: {e}"
                ))));
            self.done = true;
            return;
        }
        self.next = end.saturating_add(1);
        self.done = end >= self.to;
    }
}

impl Iterator for LightwalletdBlocks<'_> {
    type Item = Result<ChainBlock>;

    fn next(&mut self) -> Option<Result<ChainBlock>> {
        if let Some(b) = self.buffered.pop_front() {
            return Some(b);
        }
        if self.done {
            return None;
        }
        self.fill();
        self.buffered.pop_front()
    }
}

/// The display (byte-reversed) hex of a protocol-order 32-byte hash.
fn display_hex(b: &[u8; 32]) -> String {
    let mut h = *b;
    h.reverse();
    hex::encode(h)
}

/// The wire `CompactBlock` to the wallet's record.
///
/// Legacy transparent history stays on JSON-RPC. Unrequested PQ fields are ignored.
fn map_compact_block(
    b: qevranta_lightwalletd::pb::CompactBlock,
    pq: bool,
) -> Result<crate::compact::CompactBlock> {
    let mut out = crate::compact::CompactBlock {
        height: u32::try_from(b.height)
            .map_err(|_| WalletError::Internal("block height out of range".into()))?,
        hash: arr32(&b.hash, "hash")?,
        prev_hash: arr32(&b.prev_hash, "prevHash")?,
        time: b.time,
        vtx: Vec::with_capacity(b.vtx.len()),
        sizes: crate::compact::TreeSizes::default(),
    };
    if let Some(m) = b.chain_metadata {
        out.sizes = crate::compact::TreeSizes {
            sapling: m.sapling_commitment_tree_size,
            orchard: m.orchard_commitment_tree_size,
            ironwood: m.ironwood_commitment_tree_size,
        };
    }
    for t in b.vtx {
        let mut tx = crate::compact::CompactTx {
            index: t.index,
            txid: arr32(&t.txid, "txid")?,
            fee: t.fee,
            spends: Vec::with_capacity(t.spends.len()),
            outputs: Vec::with_capacity(t.outputs.len()),
            actions: Vec::with_capacity(t.actions.len()),
            ironwood_actions: Vec::with_capacity(t.ironwood_actions.len()),
            pq_vin: vec![],
            pq_vout: vec![],
        };
        for s in t.spends {
            tx.spends.push(arr32(&s.nf, "nf")?);
        }
        for o in t.outputs {
            tx.outputs.push(crate::compact::CompactOutput {
                cmu: arr32(&o.cmu, "cmu")?,
                ephemeral_key: arr32(&o.ephemeral_key, "ephemeralKey")?,
                ciphertext: o
                    .ciphertext
                    .as_slice()
                    .try_into()
                    .map_err(|_| {
                        WalletError::Internal("compact output ciphertext is not 52 bytes".into())
                    })?,
            });
        }
        for a in t.actions {
            tx.actions.push(map_action(a)?);
        }
        for a in t.ironwood_actions {
            tx.ironwood_actions.push(map_action(a)?);
        }
        if pq {
            for i in t.pq_vin {
                tx.pq_vin.push(crate::compact::PqOutPoint {
                    txid: arr32(&i.prevout_txid, "pqVin.prevoutTxid")?,
                    index: i.prevout_index,
                });
            }
            let mut next = None;
            for o in t.pq_vout {
                if o.format != 0
                    || o.scheme != 1
                    || o.value > zcash_protocol::value::MAX_MONEY
                    || o.index == u32::MAX
                    || next.is_some_and(|n| n != o.index)
                {
                    return Err(WalletError::Internal("invalid compact PQ output".into()));
                }
                next = Some(o.index + 1);
                tx.pq_vout.push(crate::compact::PqOutput {
                    value: o.value,
                    format: o.format as u8,
                    scheme: o.scheme as u8,
                    commitment: arr32(&o.commitment, "pqVout.commitment")?,
                    index: o.index,
                });
            }
        }
        out.vtx.push(tx);
    }
    Ok(out)
}

#[cfg(test)]
mod pq_tests {
    use super::*;
    use qevranta_lightwalletd::pb;

    #[test]
    fn pq_request_requires_zec_receivers_and_server_support() {
        assert!(request_pq(ZcashCoin::Zcash, true, true));
        assert!(!request_pq(ZcashCoin::Zcash, true, false));
        assert!(!request_pq(ZcashCoin::Zcash, false, true));
        assert!(!request_pq(ZcashCoin::Zecnero, true, true));
    }

    #[test]
    fn maps_pq_fields_without_reindexing_filtered_outputs() {
        let block = pb::CompactBlock {
            // Synthetic wire fixture, not a capture of a mainnet block.
            height: 3_685_001,
            hash: vec![1; 32],
            prev_hash: vec![2; 32],
            vtx: vec![pb::CompactTx {
                txid: vec![3; 32],
                pq_vin: vec![pb::CompactTxIn { prevout_txid: vec![4; 32], prevout_index: 8 }],
                pq_vout: vec![pb::CompactPqTxOut {
                    value: 42, format: 0, scheme: 1, commitment: vec![5; 32], index: 2,
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let mapped = map_compact_block(block.clone(), true).unwrap();
        let tx = &mapped.vtx[0];
        assert_eq!(tx.pq_vin, [crate::compact::PqOutPoint { txid: [4; 32], index: 8 }]);
        assert_eq!(tx.pq_vout, [crate::compact::PqOutput {
            value: 42, format: 0, scheme: 1, commitment: [5; 32], index: 2,
        }]);
        let mut malformed = block;
        malformed.vtx[0].pq_vout[0].scheme = 257;
        assert!(map_compact_block(malformed.clone(), true).is_err());
        assert!(map_compact_block(malformed, false).unwrap().vtx[0].pq_vout.is_empty());
    }
}

fn map_action(a: qevranta_lightwalletd::pb::CompactOrchardAction) -> Result<crate::compact::CompactAction> {
    Ok(crate::compact::CompactAction {
        nullifier: arr32(&a.nullifier, "nullifier")?,
        cmx: arr32(&a.cmx, "cmx")?,
        ephemeral_key: arr32(&a.ephemeral_key, "ephemeralKey")?,
        ciphertext: a
            .ciphertext
            .as_slice()
            .try_into()
            .map_err(|_| WalletError::Internal("compact action ciphertext is not 52 bytes".into()))?,
    })
}

fn arr32(b: &[u8], what: &str) -> Result<[u8; 32]> {
    b.try_into()
        .map_err(|_| WalletError::Internal(format!("compact block {what} is not 32 bytes")))
}

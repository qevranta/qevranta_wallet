//! Zecnero consensus parameters as the wallet needs them.
//!
//! Sources (zecnerod tree, checked 2026-09-24):
//! - Branch ID `0x01524D5A` ("ZMR\x01"), used as `BranchId::Nu6`:
//!   `zecnerod/vendor/zcash_protocol/src/consensus.rs` (`TryFrom<u32> for BranchId`) and
//!   `zecnerod/zebra-chain/src/parameters/network_upgrade.rs` (`CONSENSUS_BRANCH_IDS`).
//! - Activation: Overwinter..NU6 all at height 1 on Mainnet and Testnet
//!   (`zebra-chain/src/parameters/network_upgrade.rs`, `TESTNET_ACTIVATION_HEIGHTS`), so
//!   every non-genesis transaction is v5. NU1 (`0x02524D5A`, `BranchId::Nu6_2`) is active on
//!   the Testnet from `TESTNET_NU1_HEIGHT` and NU2 (`0x03524D5A`, `BranchId::Nu6_3`) from
//!   `TESTNET_NU2_HEIGHT`. Mainnet's schedule is Zecnero's own: NU1 and NU2 active from
//!   height 1 (spec A.6), no NU7. The branch id is always
//!   `branch_id_for(network, height)`, never a fixed number.
//! - NU2 changes the proof of work and makes the Testnet Orchard only; transactions stay v5
//!   ([`TX_VERSION`]) and Orchard stays on the fixed circuit. zcash_primitives suggests v6 for
//!   `Nu6_3` (Zcash's NU6.3), which zecnerod refuses, so every builder sets v5 explicitly.
//! - Transparent prefixes: `zecnerod/vendor/zcash_protocol/src/constants/{mainnet,testnet,regtest}.rs`:
//!   Mainnet P2PKH `0x0BD3` ("N1"), P2SH `0x0BD8` ("N3"); Testnet/Regtest P2PKH `0x19C4` ("nm"),
//!   P2SH `0x1959` ("n2"); WIF secret-key prefix `0x80` / `0xEF`.
//! - Coin type: Testnet/Regtest 1 (`constants/testnet.rs`); Mainnet 8733, Zecnero's SLIP-44 coin
//!   type (`constants/mainnet.rs`, zecnerod 9f2d000a6; test `mainnet_sapling_uses_coin_type_8733`).
//! - Orchard only (docs/plans/shielded-only.md, decided 2026-10-14; zecnerod
//!   `zebra-consensus/src/transaction/check.rs`, `sapling_shielded_allowed`): no transaction,
//!   coinbase included, has a Sapling Spend or Output on Mainnet from height 1, on the Testnet
//!   from NU2 (`TESTNET_NU2_HEIGHT`) and on Regtest from the node's NU2 height. Sapling notes
//!   not moved to Orchard before then can never be spent (see `Wallet::preview_move_to_orchard`).

use serde::{Deserialize, Serialize};
use zcash_primitives::transaction::TxVersion;
use zcash_protocol::consensus::{
    BlockHeight, BranchId, NetworkConstantValues, NetworkConstants, NetworkType, NetworkUpgrade,
    OrchardProtocolRevision, Parameters, MAIN_NETWORK, TEST_NETWORK,
};

use crate::error::WalletError;

/// Zecnero's Genesis consensus branch identifier, the bytes "ZMR\x01" (`BranchId::ZmrGenesis`):
/// the Testnet below NU1.
pub const ZECNERO_BRANCH_ID: u32 = 0x0152_4D5A;
/// NU1's consensus branch identifier, "ZMR\x02" (`BranchId::ZmrNu1`): the Testnet from
/// `TESTNET_NU1_HEIGHT` up to NU2, Regtest from the node's configured "NU6.2" height.
pub const ZECNERO_NU1_BRANCH_ID: u32 = 0x0252_4D5A;
/// NU1's Testnet activation height (16_529; a copy of zebra-chain's
/// `activation_heights::testnet::NU1`). Rebase-first: wallet-owned since the vendored
/// zcash_protocol became pristine upstream 0.11.0; value verified against the retired
/// Zecnero fork (vendor/zcash_protocol.zecnero-fork.bak) and the node's NU1 freeze.
pub const TESTNET_NU1_HEIGHT: u32 = 16_529;
/// NU2's consensus branch identifier, "ZMR\x03" (`BranchId::ZmrNu2`): Mainnet from height 1,
/// the Testnet from `TESTNET_NU2_HEIGHT`, Regtest from the node's configured "NU6.3" height.
pub const ZECNERO_NU2_BRANCH_ID: u32 = 0x0352_4D5A;
/// NU2's Testnet activation height (52_063; a copy of zebra-chain's
/// `activation_heights::testnet::NU2`). The Testnet is Orchard only from this height.
/// The height is re-set in zecnerod at the NU2 freeze. Wallet-owned since the rebase
/// (provenance: the retired Zecnero fork, as above).
pub const TESTNET_NU2_HEIGHT: u32 = 52_063;

/// The only transaction version Zecnero accepts on every network and at every height (NU2
/// included: zecnerod refuses v6). zcash_primitives' `Builder` defaults to v6 for `Nu6_3`, so
/// every builder calls `propose_version(TX_VERSION)`.
pub const TX_VERSION: TxVersion = TxVersion::V5;

/// NU1's Regtest activation height as the node reports it (`getblockchaininfo` "upgrades"),
/// 0 = not known yet / never. Process-wide, because Regtest's height is node configuration
/// and `ZecneroParams` is a plain value; only Regtest reads it.
static REGTEST_NU1_HEIGHT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// NU2's Regtest activation height as the node reports it, as `REGTEST_NU1_HEIGHT`.
static REGTEST_NU2_HEIGHT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Records the Regtest node's NU1 activation height (`None`: not configured).
pub fn set_regtest_nu1_height(h: Option<u32>) {
    REGTEST_NU1_HEIGHT.store(h.unwrap_or(0), std::sync::atomic::Ordering::SeqCst);
}

fn regtest_nu1_height() -> Option<u32> {
    Some(REGTEST_NU1_HEIGHT.load(std::sync::atomic::Ordering::SeqCst)).filter(|h| *h > 0)
}

/// Records the Regtest node's NU2 activation height ("NU6.3"; `None`: not configured). A
/// sync does this from `getblockchaininfo`; a caller that knows the node's configuration
/// (a pool, a faucet, a test) may set it before the first sync.
pub fn set_regtest_nu2_height(h: Option<u32>) {
    REGTEST_NU2_HEIGHT.store(h.unwrap_or(0), std::sync::atomic::Ordering::SeqCst);
}

/// The Regtest NU2 height last recorded (from the node, or from a multisig spend file).
pub fn regtest_nu2_height() -> Option<u32> {
    Some(REGTEST_NU2_HEIGHT.load(std::sync::atomic::Ordering::SeqCst)).filter(|h| *h > 0)
}

/// Unit tests that set or depend on the Regtest NU1 or NU2 height hold this.
#[cfg(test)]
pub(crate) static REGTEST_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Whether `id` is one of Zecnero's consensus branch identifiers.
pub fn is_zecnero_branch(id: u32) -> bool {
    id == ZECNERO_BRANCH_ID || id == ZECNERO_NU1_BRANCH_ID || id == ZECNERO_NU2_BRANCH_ID
}

/// Whether `id` is a consensus branch identifier this coin signs with: the three ZMR ids
/// for Zecnero, the upstream Zcash ids for Zcash. Replaces the ZMR-only `is_zecnero_branch`
/// gate at the builder/verifier checks, so a ZEC transaction is not refused for lacking a
/// ZMR branch (and a ZMR transaction is still refused a Zcash branch).
pub fn is_coin_branch(coin: ZcashCoin, id: u32) -> bool {
    match coin {
        ZcashCoin::Zecnero => is_zecnero_branch(id),
        ZcashCoin::Zcash => matches!(
            BranchId::try_from(id),
            Ok(BranchId::Sprout
                | BranchId::Overwinter
                | BranchId::Sapling
                | BranchId::Blossom
                | BranchId::Heartwood
                | BranchId::Canopy
                | BranchId::Nu5
                | BranchId::Nu6
                | BranchId::Nu6_1
                | BranchId::Nu6_2
                | BranchId::Nu6_3
                | BranchId::Nu7)
        ),
    }
}
/// SLIP-44 coin type for Zecnero Mainnet (hardened: 0x8000221D).
pub const MAINNET_COIN_TYPE: u32 = 8733;

/// Coinbase maturity (spec §5.3 CoinbaseMaturity; zebra-chain `MIN_TRANSPARENT_COINBASE_MATURITY`).
pub const COINBASE_MATURITY: u32 = 100;
/// Hash of zecnerod's built-in Regtest genesis block (observed from `zecnerod` 6.3.0 Regtest,
/// `getblockchaininfo.bestblockhash` at height 0).
pub const REGTEST_GENESIS_HASH: &str =
    "5bf29538fd9818a7968137dff4473f053a7220eef1c66ccdb20210be7db179cb";

/// Zcash Mainnet genesis block hash (the Zcash protocol's fixed mainnet genesis,
/// `00040fe8...dce08`).
pub const ZCASH_MAINNET_GENESIS_HASH: &str =
    "00040fe8ec8471911baa1db1266ea15dd06b4a8a5c453883c000b031973dce08";
/// Zcash Testnet genesis block hash (the Zcash protocol's fixed testnet genesis).
pub const ZCASH_TESTNET_GENESIS_HASH: &str =
    "05a60a92d99d85997cce3b87616c089f6124d7342af37106edc76126334a2c38";

/// Shielded-only payments (docs/plans/shielded-only.md) are an NU1 rule: on the Testnet
/// they start at NU1's activation height.
pub const TESTNET_SHIELDED_ONLY_HEIGHT: Option<u32> = Some(TESTNET_NU1_HEIGHT);

/// Blocks after which an unmined transaction expires.
pub const EXPIRY_DELTA: u32 = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Network {
    Testnet,
    Regtest,
    /// Zecnero Mainnet (API v2.3). Coin type 8733.
    Mainnet,
}

impl std::fmt::Display for Network {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Network::Testnet => "Testnet",
            Network::Regtest => "Regtest",
            Network::Mainnet => "Mainnet",
        })
    }
}

impl std::str::FromStr for Network {
    type Err = WalletError;
    fn from_str(s: &str) -> Result<Self, WalletError> {
        match s.to_ascii_lowercase().as_str() {
            "testnet" | "test" => Ok(Network::Testnet),
            "regtest" => Ok(Network::Regtest),
            "mainnet" | "main" => Ok(Network::Mainnet),
            other => Err(WalletError::Internal(format!("unknown network {other}"))),
        }
    }
}

impl Network {
    /// The `chain` field zecnerod reports in `getblockchaininfo`. zecnerod reports "test" for
    /// both Testnet and Regtest (zebra-chain `NetworkKind::bip70_network_name`), so the two are
    /// told apart by the genesis hash, see [`REGTEST_GENESIS_HASH`].
    pub fn node_chain_name(&self) -> &'static str {
        match self {
            Network::Mainnet => "main",
            _ => "test",
        }
    }

    /// BIP-44 / ZIP-32 coin type. Mainnet: 8733, decided on 2026-09-24 and checked
    /// as unassigned in SLIP-44. zecnerod's vendored `constants/mainnet.rs` `COIN_TYPE` holds the
    /// same value, and `check_linked_constants` refuses a build where the two differ. Testnet
    /// and Regtest: 1, read from the vendored constants.
    pub fn coin_type(&self) -> u32 {
        match self {
            Network::Mainnet => MAINNET_COIN_TYPE,
            Network::Testnet | Network::Regtest => self.params().coin_type(),
        }
    }

    /// First block from which transparent outputs are allowed only in coinbase, so the wallet
    /// pays only shielded addresses: Mainnet 1 (from genesis), Testnet the network upgrade's
    /// activation height. Regtest follows the node's configurable knob, which the wallet
    /// cannot see: `None` here, see `Wallet::set_shielded_only`.
    pub fn shielded_only_height(&self) -> Option<u32> {
        match self {
            Network::Mainnet => Some(1),
            Network::Testnet => TESTNET_SHIELDED_ONLY_HEIGHT,
            Network::Regtest => regtest_nu1_height(),
        }
    }

    /// Whether a transaction mined at `height` may not have transparent outputs.
    pub fn shielded_only_at(&self, height: u32) -> bool {
        self.shielded_only_height().is_some_and(|a| height >= a)
    }

    /// The first height at which no transaction may have a Sapling Spend or Output (Orchard
    /// only): Mainnet 1, the Testnet NU2 (`TESTNET_NU2_HEIGHT`), Regtest the node's NU2 height
    /// once a sync has read it (`None`: Sapling at every height). API v4.4.
    pub fn orchard_only_height(&self) -> Option<u32> {
        match self {
            Network::Mainnet => Some(1),
            Network::Testnet | Network::Regtest => self.nu2_height(),
        }
    }

    /// Whether a transaction mined at `height` may have Sapling Spends or Outputs: below
    /// [`Network::orchard_only_height`]. Mainnet: its genesis block only; the Testnet below
    /// NU2; Regtest below the node's NU2 height, or always while it has none (a Regtest wallet
    /// can also take Mainnet's rule with `Wallet::set_orchard_only`). API v4.3; a height gate
    /// on the Testnet and Regtest since v4.4.
    pub fn sapling_allowed_at(&self, height: u32) -> bool {
        self.orchard_only_height().is_none_or(|h| height < h)
    }

    /// NU1's activation height: Mainnet 1 (NU1 active from height 1), the
    /// Testnet `TESTNET_NU1_HEIGHT`, Regtest the node's "NU6.2" height as last read from
    /// `getblockchaininfo` (`None` until a sync has seen it, or when the node has none).
    pub fn nu1_height(&self) -> Option<u32> {
        match self {
            Network::Mainnet => Some(1),
            Network::Testnet => Some(TESTNET_NU1_HEIGHT),
            Network::Regtest => regtest_nu1_height(),
        }
    }

    /// NU2's activation height: Mainnet 1 (NU2 active from height 1), the Testnet
    /// `TESTNET_NU2_HEIGHT`, Regtest the node's "NU6.3" height as last read from
    /// `getblockchaininfo` (`None` until a sync has seen it, or when the node has none).
    /// API v4.4.
    pub fn nu2_height(&self) -> Option<u32> {
        match self {
            Network::Mainnet => Some(1),
            Network::Testnet => Some(TESTNET_NU2_HEIGHT),
            Network::Regtest => regtest_nu2_height(),
        }
    }

    /// Whether a transaction mined at `height` may carry Orchard (spends, outputs, change):
    /// from NU1 only (API v4.0). Before NU1 the Testnet's older nodes map the Genesis branch
    /// to the pre-NU6.2 Orchard circuit, so the wallet builds no Orchard bundle there: a
    /// shield goes to Sapling, a unified address is paid through its Sapling receiver, and
    /// Orchard notes wait for NU1. A Regtest node without an NU1 height counts as before NU1.
    pub fn orchard_at(&self, height: u32) -> bool {
        self.nu1_height().is_some_and(|a| height >= a)
    }

    pub fn default_rpc_port(&self) -> u16 {
        match self {
            Network::Testnet => 18732,
            // zecnerod's Regtest has no port of its own in the specification;
            // `zecnerod generate --network regtest` uses the Testnet one.
            Network::Regtest => 18732,
            Network::Mainnet => 8732,
        }
    }

    /// The default RPC port of `coin` on this network. Zecnero keeps its own ports
    /// (`default_rpc_port`); Zcash uses the zcashd/Zebra defaults (8232 mainnet,
    /// 18232 testnet).
    pub fn default_rpc_port_for(&self, coin: ZcashCoin) -> u16 {
        match coin {
            ZcashCoin::Zecnero => self.default_rpc_port(),
            ZcashCoin::Zcash => match self {
                Network::Mainnet => 8232,
                _ => 18232,
            },
        }
    }

    /// The `chain` field a node of `coin` reports in `getblockchaininfo`. Both coins
    /// report "main" on Mainnet and "test" on Testnet/Regtest, so the chain name alone
    /// does not identify the coin; the genesis hash does (see [`genesis_hash_for`]).
    pub fn node_chain_name_for(&self, coin: ZcashCoin) -> &'static str {
        match coin {
            ZcashCoin::Zecnero => self.node_chain_name(),
            ZcashCoin::Zcash => self.node_chain_name(),
        }
    }

    /// The hash of block 0 of `coin` on this network, where the project pins one.
    /// Zecnero pins its Regtest genesis (its only pinned one); Zcash pins Mainnet and
    /// Testnet, whose genesis blocks are fixed by the consensus protocol. `None` where
    /// no hash is pinned (Zecnero Mainnet/Testnet, ZEC Regtest which is unsupported).
    pub fn genesis_hash_for(&self, coin: ZcashCoin) -> Option<&'static str> {
        match (coin, self) {
            (ZcashCoin::Zecnero, Network::Regtest) => Some(REGTEST_GENESIS_HASH),
            (ZcashCoin::Zcash, Network::Mainnet) => Some(ZCASH_MAINNET_GENESIS_HASH),
            (ZcashCoin::Zcash, Network::Testnet) => Some(ZCASH_TESTNET_GENESIS_HASH),
            _ => None,
        }
    }

    pub fn params(&self) -> ZecneroParams {
        ZecneroParams(*self)
    }
}

/// `zcash_protocol` consensus parameters with Zecnero's activation heights.
#[derive(Clone, Copy, Debug)]
pub struct ZecneroParams(pub Network);

impl Parameters for ZecneroParams {
    fn network_type(&self) -> NetworkType {
        match self.0 {
            Network::Testnet => NetworkType::Test,
            Network::Regtest => NetworkType::Regtest,
            Network::Mainnet => NetworkType::Main,
        }
    }

    fn activation_height(&self, nu: NetworkUpgrade) -> Option<BlockHeight> {
        // Zecnero's own schedule on every network. Never the vendored Zcash `MAIN_NETWORK`
        // table (its heights are Zcash's: Nu6.3 at 3,428,143, NU7 at 3,543,405), which is
        // only the ZEC coin's schedule (ZcashParams).
        // Zecnero's "Genesis" upgrade at height 1 incorporates Overwinter through NU6. NU1
        // (the `Nu6_2` variant, branch 0x02524D5A; `Nu6_1` falls forward to it) and NU2 (the
        // `Nu6_3` variant, branch 0x03524D5A) are active from height 1 on Mainnet (spec A.6:
        // Mainnet launches Orchard-only under NU2), from TESTNET_NU1_HEIGHT /
        // TESTNET_NU2_HEIGHT on the Testnet, and from the node's configured heights on
        // Regtest (docs/plans/nu-upgrade.md, docs/plans/nu2-randomx-v2.md). No NU7.
        let (nu1, nu2) = match self.0 {
            Network::Mainnet => (Some(1), Some(1)),
            Network::Testnet => (Some(TESTNET_NU1_HEIGHT), Some(TESTNET_NU2_HEIGHT)),
            Network::Regtest => (regtest_nu1_height(), regtest_nu2_height()),
        };
        #[allow(unreachable_patterns)]
        match nu {
            NetworkUpgrade::Overwinter
            | NetworkUpgrade::Sapling
            | NetworkUpgrade::Blossom
            | NetworkUpgrade::Heartwood
            | NetworkUpgrade::Canopy
            | NetworkUpgrade::Nu5
            | NetworkUpgrade::Nu6 => Some(BlockHeight::from_u32(1)),
            NetworkUpgrade::Nu6_1 | NetworkUpgrade::Nu6_2 => nu1.map(BlockHeight::from_u32),
            NetworkUpgrade::Nu6_3 => nu2.map(BlockHeight::from_u32),
            _ => None,
        }
    }

    /// Zecnero's address encodings, coin types and prefixes (specification section 5.11),
    /// from the retired Zecnero fork's `constants/{mainnet,testnet,regtest}.rs`
    /// (`vendor/zcash_protocol.zecnero-fork.bak`, the provenance record). Since the
    /// rebase to pristine upstream 0.11.0 the vendored crate serves Zcash's values
    /// for these network types, so the wallet states Zecnero's here and every
    /// `NetworkConstants` call in the process reports them. A Zcash encoding is
    /// rejected by these values and a Zecnero encoding by Zcash's, in both
    /// directions. `check_linked_constants` refuses a build where they drifted.
    fn constant_values(&self) -> NetworkConstantValues {
        // Regtest shares Testnet's coin type, secret-key prefix and transparent
        // address prefixes, exactly as the fork's constants/regtest.rs defines
        // them (as references, so the two cannot drift apart).
        let (coin_type, hrps, prefixes) = match self.0 {
            Network::Mainnet => (
                8733,
                (
                    "zmr-secret-extended-key-main",
                    "nxviews",
                    "ns",
                    "ntex",
                    "nu",
                    "nuview",
                    "nuivk",
                ),
                ([0x08, 0x75], [0x0B, 0xD3], [0x80], [0x0B, 0xD8]),
            ),
            Network::Testnet => (
                1,
                (
                    "zmr-secret-extended-key-test",
                    "nxviewtestsapling",
                    "ntestsapling",
                    "ntextest",
                    "nutest",
                    "nuviewtest",
                    "nuivktest",
                ),
                ([0x12, 0x0B], [0x19, 0xC4], [0xEF], [0x19, 0x59]),
            ),
            Network::Regtest => (
                1,
                (
                    "zmr-secret-extended-key-regtest",
                    "nxviewregtestsapling",
                    "nregtestsapling",
                    "ntexregtest",
                    "nuregtest",
                    "nuviewregtest",
                    "nuivkregtest",
                ),
                ([0x12, 0x0B], [0x19, 0xC4], [0xEF], [0x19, 0x59]),
            ),
        };
        let (hrp_xsk, hrp_xfvk, hrp_payment, hrp_tex, hrp_ua, hrp_ufvk, hrp_uivk) = hrps;
        let (b58_sprout, b58_pubkey, b58_secret, b58_script) = prefixes;
        NetworkConstantValues {
            coin_type,
            hrp_sapling_extended_spending_key: hrp_xsk,
            hrp_sapling_extended_full_viewing_key: hrp_xfvk,
            hrp_sapling_payment_address: hrp_payment,
            b58_sprout_address_prefix: b58_sprout,
            b58_pubkey_address_prefix: b58_pubkey,
            b58_secret_key_prefix: b58_secret,
            b58_script_address_prefix: b58_script,
            hrp_tex_address: hrp_tex,
            hrp_unified_address: hrp_ua,
            hrp_unified_fvk: hrp_ufvk,
            hrp_unified_ivk: hrp_uivk,
        }
    }
}

// ============================================================================
// Zcash family: the ZEC half (first slice -- additive; ZMR paths unchanged)
// ============================================================================
//
// The wallet's consensus layer is the Zcash *family* layer (inventory §11, L2):
// it is parameterized per coin by a `ZcashCoin`. A coin outside the Zcash
// family (Monero, Litecoin, ...) gets its own family module -- it is never an arm
// of this enum. ZMR values stay in `ZecneroParams`/`Network` methods above;
// ZEC values are taken from the vendored pristine upstream `zcash_protocol`
// (vendor/zcash_protocol/src/constants/{mainnet,testnet}.rs) and the
// activation/branch tables in consensus.rs -- verified against the source.

/// A coin of the Zcash family: the coins this wallet's consensus layer can
/// describe. ZEC is mainnet-focus; its testnet is supported, its regtest is
/// deliberately absent (no ZEC regtest node exists in this project).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ZcashCoin {
    /// Zecnero (ZMR) -- the original coin, values in `ZecneroParams`.
    Zecnero,
    /// Zcash (ZEC) -- upstream values; mainnet and testnet only.
    Zcash,
}

impl std::fmt::Display for ZcashCoin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ZcashCoin::Zecnero => "zecnero",
            ZcashCoin::Zcash => "zcash",
        })
    }
}

impl std::str::FromStr for ZcashCoin {
    type Err = WalletError;
    fn from_str(s: &str) -> Result<Self, WalletError> {
        match s.to_ascii_lowercase().as_str() {
            "zecnero" | "zmr" => Ok(ZcashCoin::Zecnero),
            "zcash" | "zec" => Ok(ZcashCoin::Zcash),
            other => Err(WalletError::Internal(format!("unknown coin {other}"))),
        }
    }
}

/// `zcash_protocol` parameters for one (coin, network) pair. The `Parameters`
/// impl carries the coin's `constant_values()`, activation heights and so on.
/// For `Zecnero` it delegates to `ZecneroParams` so the ZMR behaviour is
/// untouched; for `Zcash` it returns upstream's values.
#[derive(Clone, Copy, Debug)]
pub struct ZcashParams {
    pub coin: ZcashCoin,
    pub network: Network,
}

impl ZcashParams {
    pub fn new(coin: ZcashCoin, network: Network) -> Self {
        Self { coin, network }
    }

    /// ZEC is mainnet and testnet only in this project (the public wallet is
    /// mainnet-focused; regtest is a ZMR dev facility). The wallet's coin gate
    /// (slice 2) calls this at create/restore/open.
    pub fn ensure_supported(&self) -> Result<(), WalletError> {
        match (self.coin, self.network) {
            (ZcashCoin::Zcash, Network::Regtest) => Err(WalletError::Internal(
                "Zcash (ZEC) Regtest is not supported by this wallet".into(),
            )),
            _ => Ok(()),
        }
    }

    /// Whether this coin is live for the wallet, not just consensus-supported.
    ///
    /// The ZEC coin layer is live (Phase 1): key derivation takes the coin's ZIP-32
    /// coin type from `ZcashParams`, address encodings take its HRPs and Base58
    /// prefixes, viewing keys accept the ZEC prefixes, and the node layer uses the
    /// coin's default RPC port. `ensure_supported()` still refuses ZEC+Regtest.
    pub fn ensure_coin_live(&self) -> Result<(), WalletError> {
        Ok(())
    }
}

impl Parameters for ZcashParams {
    fn network_type(&self) -> NetworkType {
        match self.network {
            Network::Testnet => NetworkType::Test,
            Network::Regtest => NetworkType::Regtest,
            Network::Mainnet => NetworkType::Main,
        }
    }

    fn activation_height(&self, nu: NetworkUpgrade) -> Option<BlockHeight> {
        match self.coin {
            ZcashCoin::Zecnero => ZecneroParams(self.network).activation_height(nu),
            ZcashCoin::Zcash => match self.network {
                // The vendored upstream parameter sets (consensus.rs):
                // MAIN_NETWORK (mainnet) and TEST_NETWORK (testnet).
                Network::Mainnet => MAIN_NETWORK.activation_height(nu),
                Network::Testnet => TEST_NETWORK.activation_height(nu),
                // ZEC Regtest is unsupported; never reached via supported paths
                // (use `ensure_supported()` -- see the wallet's coin gate).
                Network::Regtest => None,
            },
        }
    }

    /// The coin's address encodings, coin types and prefixes. ZMR delegates to
    /// `ZecneroParams`; ZEC returns the vended upstream `constants` values.
    fn constant_values(&self) -> NetworkConstantValues {
        match self.coin {
            ZcashCoin::Zecnero => ZecneroParams(self.network).constant_values(),
            ZcashCoin::Zcash => zcash_constant_values(self.network),
        }
    }
}

/// The vended upstream `zcash_protocol::constants::{mainnet,testnet}` values,
/// assembled exactly as that crate's own `Parameters` impl does (same names,
/// same numbers). Kept explicit so a `check_coin_constants(Zcash, ...)` can pin
/// them and refuse a drifted build.
fn zcash_constant_values(network: Network) -> NetworkConstantValues {
    match network {
        Network::Mainnet => NetworkConstantValues {
            coin_type: 133,
            hrp_sapling_extended_spending_key: "secret-extended-key-main",
            hrp_sapling_extended_full_viewing_key: "zxviews",
            hrp_sapling_payment_address: "zs",
            b58_sprout_address_prefix: [0x16, 0x9a],
            b58_pubkey_address_prefix: [0x1c, 0xb8],
            b58_secret_key_prefix: [0x80],
            b58_script_address_prefix: [0x1c, 0xbd],
            hrp_tex_address: "tex",
            hrp_unified_address: "u",
            hrp_unified_fvk: "uview",
            hrp_unified_ivk: "uivk",
        },
        Network::Testnet => NetworkConstantValues {
            coin_type: 1,
            hrp_sapling_extended_spending_key: "secret-extended-key-test",
            hrp_sapling_extended_full_viewing_key: "zxviewtestsapling",
            hrp_sapling_payment_address: "ztestsapling",
            b58_sprout_address_prefix: [0x16, 0xb6],
            b58_pubkey_address_prefix: [0x1d, 0x25],
            b58_secret_key_prefix: [0xef],
            b58_script_address_prefix: [0x1c, 0xba],
            hrp_tex_address: "textest",
            hrp_unified_address: "utest",
            hrp_unified_fvk: "uviewtest",
            hrp_unified_ivk: "uivktest",
        },
        // ZEC Regtest is unsupported; mirror the ZMR/Regtest shape so the
        // function is total (never called for ZEC+Regtest: ensure_supported).
        Network::Regtest => zcash_constant_values(Network::Testnet),
    }
}

/// The per-coin consensus policy constants: the rules a coin of the Zcash family
/// applies that `zcash_protocol`'s `Parameters` does not carry (transaction
/// version, expiry delta, coinbase maturity), or that only one coin has (Zecnero's
/// shielded-only and Orchard-only rules). Every wallet rule that differs per coin
/// reads from here, so a new coin adds its arm once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CoinPolicy {
    pub coin: ZcashCoin,
    pub network: Network,
}

impl CoinPolicy {
    pub fn new(coin: ZcashCoin, network: Network) -> Self {
        Self { coin, network }
    }

    /// Blocks after a coinbase output before it can be spent: 100 on both coins
    /// (Zecnero spec A5.3 `CoinbaseMaturity`; Zcash protocol A 7.1.2,
    /// `zcash_protocol::consensus::COINBASE_MATURITY_BLOCKS`).
    pub fn coinbase_maturity(&self) -> u32 {
        match self.coin {
            ZcashCoin::Zecnero => COINBASE_MATURITY,
            ZcashCoin::Zcash => zcash_protocol::consensus::COINBASE_MATURITY_BLOCKS,
        }
    }

    /// The transaction version for a transaction built for consensus branch
    /// `branch`: v5 on every Zecnero branch (zecnerod refuses v6); upstream's
    /// choice for a ZEC branch (v5 through Nu6.2, v6 from Nu6.3 / NU7).
    pub fn tx_version_for_branch(&self, branch: BranchId) -> TxVersion {
        tx_version_for_branch(self.coin, branch)
    }

    /// The transaction version for a transaction mined at `height`.
    pub fn tx_version(&self, height: u32) -> TxVersion {
        tx_version_for_branch(self.coin, branch_id_for(self.coin, self.network, height))
    }

    /// The expiry delta in blocks for a transaction built for `target`:
    /// Zecnero's 40 on every branch; ZEC's upstream default for the branch (20
    /// before Blossom, 40 through Nu6.3, 120 from NU7).
    pub fn expiry_delta(&self, target: u32) -> u32 {
        match self.coin {
            ZcashCoin::Zecnero => EXPIRY_DELTA,
            ZcashCoin::Zcash => zcash_primitives::transaction::builder::default_tx_expiry_delta(
                branch_id_for(self.coin, self.network, target),
            ),
        }
    }

    /// The expiry height for a transaction built for `target`: `target +` the
    /// coin's expiry delta, capped below the next change of consensus branch (and,
    /// with transparent outputs, below the shielded-only height where the coin has
    /// that rule). `None` when no valid expiry exists.
    pub fn expiry_for(&self, target: u32, transparent_outputs: bool) -> Option<u32> {
        let mut expiry = target.saturating_add(self.expiry_delta(target));
        let branch = branch_id_for(self.coin, self.network, target);
        if let Some(h) =
            (target + 1..=expiry).find(|h| branch_id_for(self.coin, self.network, *h) != branch)
        {
            expiry = h - 1;
        }
        if transparent_outputs {
            if let Some(a) = self.shielded_only_height() {
                if target >= a {
                    return None;
                }
                expiry = expiry.min(a - 1);
            }
        }
        Some(expiry)
    }

    /// `expiry` capped below the Orchard-only height where the coin has that rule
    /// (so a Sapling transaction expires instead of being refused there);
    /// `None` from that height on: no Sapling at all.
    pub fn sapling_expiry(&self, target: u32, expiry: u32) -> Option<u32> {
        match self.orchard_only_height() {
            Some(h) if target >= h => None,
            Some(h) => Some(expiry.min(h - 1)),
            None => Some(expiry),
        }
    }

    /// First height from which transparent outputs are allowed only in coinbase:
    /// Zecnero's rule (Mainnet 1, Testnet NU1, Regtest the node's NU1). ZEC has
    /// no such consensus rule, so `None`.
    pub fn shielded_only_height(&self) -> Option<u32> {
        match self.coin {
            ZcashCoin::Zecnero => self.network.shielded_only_height(),
            ZcashCoin::Zcash => None,
        }
    }

    pub fn shielded_only_at(&self, height: u32) -> bool {
        self.shielded_only_height().is_some_and(|a| height >= a)
    }

    /// First height from which Sapling is not allowed (Orchard only): Zecnero's
    /// rule (Mainnet 1, the Testnet NU2, Regtest the node's NU2). ZEC has none,
    /// so `None` (Sapling stays valid through Nu6.3 / NU7 in the vendored tables).
    pub fn orchard_only_height(&self) -> Option<u32> {
        match self.coin {
            ZcashCoin::Zecnero => self.network.orchard_only_height(),
            ZcashCoin::Zcash => None,
        }
    }

    /// First height at which a transaction may carry Orchard: Zecnero's NU1 (the
    /// fixed post-NU6.2 circuit); ZEC's Nu5 activation.
    pub fn orchard_from_height(&self) -> Option<u32> {
        match self.coin {
            ZcashCoin::Zecnero => self.network.nu1_height(),
            ZcashCoin::Zcash => ZcashParams::new(self.coin, self.network)
                .activation_height(NetworkUpgrade::Nu5)
                .map(u32::from),
        }
    }

    pub fn orchard_at(&self, height: u32) -> bool {
        self.orchard_from_height().is_some_and(|a| height >= a)
    }

    /// First height at which the Ironwood pool exists: ZEC's Nu6.3 activation
    /// (ZIP 258). Ironwood is a ZEC-only pool — Zecnero has none (`None`).
    pub fn ironwood_from_height(&self) -> Option<u32> {
        match self.coin {
            ZcashCoin::Zecnero => None,
            ZcashCoin::Zcash => ZcashParams::new(self.coin, self.network)
                .activation_height(NetworkUpgrade::Nu6_3)
                .map(u32::from),
        }
    }

    /// Whether a transaction mined at `height` must put its new shielded value
    /// in the Ironwood pool: from Nu6.3 on the ZEC network, where the Orchard
    /// pool is spend-only (ZIP 258: `valueBalanceOrchard >= 0`, no new value in;
    /// ZIP 229: transfers between users create notes in the Ironwood pool).
    pub fn ironwood_at(&self, height: u32) -> bool {
        self.ironwood_from_height().is_some_and(|a| height >= a)
    }

    /// First height at which a transaction may carry Sapling: Zecnero's genesis
    /// (height 1); ZEC's Sapling activation.
    pub fn sapling_from_height(&self) -> Option<u32> {
        match self.coin {
            ZcashCoin::Zecnero => Some(1),
            ZcashCoin::Zcash => ZcashParams::new(self.coin, self.network)
                .activation_height(NetworkUpgrade::Sapling)
                .map(u32::from),
        }
    }

    pub fn sapling_allowed_at(&self, height: u32) -> bool {
        match self.coin {
            ZcashCoin::Zecnero => self.network.sapling_allowed_at(height),
            ZcashCoin::Zcash => {
                self.sapling_from_height().is_some_and(|a| height >= a)
                    && self.orchard_only_height().is_none_or(|h| height < h)
            }
        }
    }
}

/// The transaction version a coin uses under consensus branch `branch`: v5 on
/// every Zecnero branch (zecnerod refuses v6); upstream's `suggested_for_branch`
/// for ZEC (v5 through Nu6.2, v6 from Nu6.3 = Ironwood, still v6 at NU7 and
/// NU8 — ZIP 280 accepts v5/v6/v7 but only newer `nutachyon` builds define a
/// v7 `TxVersion`, so this build's newest is v6).
pub fn tx_version_for_branch(coin: ZcashCoin, branch: BranchId) -> TxVersion {
    match coin {
        ZcashCoin::Zecnero => TX_VERSION,
        ZcashCoin::Zcash => TxVersion::suggested_for_branch(branch),
    }
}
/// Per-coin fail-closed guard (the redesign of `check_linked_constants` for
/// the Zcash family). ZMR keeps every assertion it had (those pin the three
/// patches); ZEC gets its own: the upstream branch ids and heights and the
/// ZEC address constants, so a mis-linked `zcash_protocol` is refused rather
/// than signing the wrong branch or encoding wrong addresses.
pub fn check_coin_constants(coin: ZcashCoin) -> Result<(), WalletError> {
    match coin {
        ZcashCoin::Zecnero => check_linked_constants(),
        ZcashCoin::Zcash => {
            // Branch id <-> u32 round-trips for the ZEC upgrades the wallet builds for.
            if u32::from(BranchId::Nu6_3) != 0x37a5_165b
                || BranchId::try_from(0x37a5_165b) != Ok(BranchId::Nu6_3)
                || u32::from(BranchId::Nu7) != 0x7719_0ad9
                || BranchId::try_from(0x7719_0ad9) != Ok(BranchId::Nu7)
                || u32::from(BranchId::Nu8) != 0x42e1_3092
                || BranchId::try_from(0x42e1_3092) != Ok(BranchId::Nu8)
            {
                return Err(WalletError::Internal(
                    "this build is linked against a non-upstream zcash_protocol (ZEC branch ids differ); refusing to run".into(),
                ));
            }
            // Activation heights: Nu6.3 mainnet 3,428,143, Nu7 mainnet 3,543,405.
            let m = MAIN_NETWORK;
            if m.activation_height(NetworkUpgrade::Nu6_3) != Some(BlockHeight::from_u32(3_428_143))
                || m.activation_height(NetworkUpgrade::Nu7) != Some(BlockHeight::from_u32(3_543_405))
                || m.activation_height(NetworkUpgrade::Nu8) != Some(BlockHeight::from_u32(3_685_000))
            {
                return Err(WalletError::Internal(
                    "this build's ZEC activation heights differ from upstream (Nu6.3 3,428,143 / Nu7 3,543,405 / Nu8 3,685,000); refusing to run".into(),
                ));
            }
            // The ZEC address values the wallet serves must equal the vendored crate's own
            // upstream constants table (`constants/{mainnet,testnet}.rs`, reached through
            // `NetworkConstantValues::for_network_type`), not just the wallet's copy of it:
            // a `zcash_protocol` whose upstream constants drifted is refused here.
            for (net, nt) in [
                (Network::Mainnet, NetworkType::Main),
                (Network::Testnet, NetworkType::Test),
            ] {
                let c = ZcashParams::new(ZcashCoin::Zcash, net);
                if c.constant_values() != NetworkConstantValues::for_network_type(nt)
                    || c.coin_type() != nt.coin_type()
                    || c.hrp_unified_address() != nt.hrp_unified_address()
                    || c.hrp_sapling_payment_address() != nt.hrp_sapling_payment_address()
                {
                    return Err(WalletError::Internal(
                        "this build is linked against non-ZEC address constants; refusing to run".into(),
                    ));
                }
            }
            // The ZEC testnet schedule is pinned too: the mainnet heights above say nothing
            // about it, and `BranchId::for_height` over `TEST_NETWORK` is the ZEC selection.
            if TEST_NETWORK.activation_height(NetworkUpgrade::Nu6_3)
                != Some(BlockHeight::from_u32(4_134_000))
                || TEST_NETWORK.activation_height(NetworkUpgrade::Nu7)
                    != Some(BlockHeight::from_u32(4_465_026))
                || TEST_NETWORK.activation_height(NetworkUpgrade::Nu8)
                    != Some(BlockHeight::from_u32(4_726_000))
                || BranchId::for_height(&TEST_NETWORK, BlockHeight::from_u32(4_134_000 - 1))
                    != BranchId::Nu6_2
                || BranchId::for_height(&TEST_NETWORK, BlockHeight::from_u32(4_134_000))
                    != BranchId::Nu6_3
            {
                return Err(WalletError::Internal(
                    "this build's ZEC testnet schedule differs from upstream (Nu6.3 4,134,000 / Nu7 4,465,026 / Nu8 4,726,000); refusing to run".into(),
                ));
            }
            Ok(())
        }
    }
}
/// Guards against a build that silently picked up upstream (Zcash) `zcash_protocol`
/// instead of zecnerod's vendored copy: the ZMR `BranchId` variants round-trip check and
/// the Mainnet schedule check refuse such a build. The address-constant assertions below
/// are regression pins on Zecnero's own values (which the wallet supplies through
/// `ZecneroParams::constant_values`), not mis-link guards. Called before any key
/// derivation or signing.
pub fn check_linked_constants() -> Result<(), WalletError> {
    // The ZMR branch variants and their u32s: the vendored crate must carry them
    // (rebase-first patch) and they must round-trip. BranchId::for_height can
    // never produce them (UPGRADES_IN_ORDER), so these assertions pin the
    // variant<->id mapping itself.
    if u32::from(BranchId::ZmrGenesis) != ZECNERO_BRANCH_ID
        || u32::from(BranchId::ZmrNu1) != ZECNERO_NU1_BRANCH_ID
        || u32::from(BranchId::ZmrNu2) != ZECNERO_NU2_BRANCH_ID
        || BranchId::try_from(ZECNERO_BRANCH_ID) != Ok(BranchId::ZmrGenesis)
        || BranchId::try_from(ZECNERO_NU1_BRANCH_ID) != Ok(BranchId::ZmrNu1)
        || BranchId::try_from(ZECNERO_NU2_BRANCH_ID) != Ok(BranchId::ZmrNu2)
    {
        return Err(WalletError::Internal(
            "this build is linked against a non-Zecnero zcash_protocol (no ZMR branch variants); refusing to run".into(),
        ));
    }
    let t = ZecneroParams(Network::Testnet);
    let mainnet_first = u32::from(branch_id_for(ZcashCoin::Zecnero, Network::Mainnet, 1));
    // Address constants (specification section 5.11, via ZecneroParams::constant_values).
    if t.b58_pubkey_address_prefix() != [0x19, 0xC4]
        || t.b58_script_address_prefix() != [0x19, 0x59]
        || t.coin_type() != 1
        || ZecneroParams(Network::Mainnet).coin_type() != MAINNET_COIN_TYPE
        || ZecneroParams(Network::Mainnet).b58_pubkey_address_prefix() != [0x0B, 0xD3]
        || ZecneroParams(Network::Mainnet).b58_script_address_prefix() != [0x0B, 0xD8]
        || t.hrp_unified_address() != "nutest"
        || ZecneroParams(Network::Mainnet).hrp_unified_address() != "nu"
    {
        return Err(WalletError::Internal(
            "this build is linked against non-Zecnero address constants; refusing to run".into(),
        ));
    }
    // The schedule the Parameters impl serves for Zecnero Mainnet: NU1 and NU2 active
    // from height 1 and no NU7 (spec A.6: Mainnet launches Orchard-only under NU2).
    // `branch_at_height` reads this schedule, so a Mainnet schedule that starts under NU1
    // or Genesis -- or that picked up the vendored Zcash table (Nu6.3 at 3,428,143) --
    // is refused here, and `mainnet_first` above is derived from it, not from a literal.
    let mp = ZecneroParams(Network::Mainnet);
    if mp.activation_height(NetworkUpgrade::Nu6_1) != Some(BlockHeight::from_u32(1))
        || mp.activation_height(NetworkUpgrade::Nu6_2) != Some(BlockHeight::from_u32(1))
        || mp.activation_height(NetworkUpgrade::Nu6_3) != Some(BlockHeight::from_u32(1))
        || mp.activation_height(NetworkUpgrade::Nu7).is_some()
    {
        return Err(WalletError::Internal(
            "this build's Zecnero Mainnet schedule is not NU1 + NU2 from height 1; refusing to run".into(),
        ));
    }
    check_mainnet_branch(mainnet_first)?;
    // The wallet-selected schedule (branch_at_height): Mainnet is NU2 from 1; the
    // Testnet Genesis -> NU1 -> NU2 at the frozen heights, and the u32s of the
    // wallet-selected variants are the Zecnero ones pinned above.
    if mainnet_first != ZECNERO_NU2_BRANCH_ID
        || u32::from(branch_id_for(ZcashCoin::Zecnero, Network::Testnet, 1)) != ZECNERO_BRANCH_ID
        || u32::from(branch_id_for(ZcashCoin::Zecnero, Network::Testnet, TESTNET_NU1_HEIGHT)) != ZECNERO_NU1_BRANCH_ID
        || u32::from(branch_id_for(ZcashCoin::Zecnero, Network::Testnet, TESTNET_NU2_HEIGHT - 1))
            != ZECNERO_NU1_BRANCH_ID
        || u32::from(branch_id_for(ZcashCoin::Zecnero, Network::Testnet, TESTNET_NU2_HEIGHT)) != ZECNERO_NU2_BRANCH_ID
    {
        return Err(WalletError::Internal(
            "this build's branch schedule does not match Zecnero's (Genesis/NU1/NU2); refusing to run".into(),
        ));
    }
    // NU1 and NU2 keep Orchard on the fixed post-NU6.2 circuit (V2), and v5 is
    // valid under every Zecnero branch. A zcash_protocol that maps the Zecnero
    // variants to InsecureV1 (an unpatched crate) must never be linked.
    let revision = BranchId::ZmrGenesis.orchard_protocol_revision();
    if ![BranchId::ZmrGenesis, BranchId::ZmrNu1, BranchId::ZmrNu2]
        .iter()
        .all(|b| {
            b.orchard_protocol_revision() == Some(OrchardProtocolRevision::V2)
                && TX_VERSION.valid_in_branch(*b)
        })
    {
        return Err(WalletError::Internal(format!(
            "this build maps Zecnero's branches to Orchard revision {revision:?}, not the fixed post-NU6.2 circuit (V2); refusing to run"
        )));
    }
    Ok(())
}

/// The expiry height for a transaction built for block `target`: `target + EXPIRY_DELTA`,
/// capped so the transaction can never be mined under rules it was not built for:
/// - below any change of consensus branch within the window (as zcashd does at a network
///   upgrade: a transaction signed for one branch is invalid after the next activates);
/// - with transparent outputs, below the shielded-only activation height, so a payment
///   built just before the upgrade expires instead of being mined after it.
///
/// Returns `None` when no valid expiry exists (transparent outputs at or after activation).
#[deprecated(note = "Zecnero only; use CoinPolicy::expiry_for")]
pub fn expiry_for(network: Network, target: u32, transparent_outputs: bool) -> Option<u32> {
    CoinPolicy::new(ZcashCoin::Zecnero, network).expiry_for(target, transparent_outputs)
}

/// `expiry` (from [`expiry_for`]) for a transaction with a Sapling Spend or Output built for
/// block `target`, capped below [`Network::orchard_only_height`] so that it expires instead of
/// being refused there. On the Testnet and Regtest NU2 also changes the branch id, so
/// `expiry_for` caps it already; this keeps the rule where Orchard only starts without a new
/// branch id. `None` from that height on: no Sapling at all. API v4.4.
#[deprecated(note = "Zecnero only; use CoinPolicy::sapling_expiry")]
pub fn sapling_expiry(network: Network, target: u32, expiry: u32) -> Option<u32> {
    CoinPolicy::new(ZcashCoin::Zecnero, network).sapling_expiry(target, expiry)
}

/// Refuses a build whose Zecnero Mainnet schedule does not start under NU2: Mainnet launches
/// with NU1 and NU2 active from height 1, and the branch in effect there is NU2's (Zecnero spec
/// §6, 2026.1.2). A zecnerod tree from before the testnet gate (founder/gate-v1, the 0.3.2
/// kit's) starts Mainnet under NU1, whose branch id Mainnet nodes refuse from height 1.
fn check_mainnet_branch(first: u32) -> Result<(), WalletError> {
    if first != ZECNERO_NU2_BRANCH_ID {
        return Err(WalletError::Internal(format!(
            "this build signs Mainnet with branch {first:#010x}, not NU2's {ZECNERO_NU2_BRANCH_ID:#010x}; refusing to run"
        )));
    }
    Ok(())
}

/// Branch ID for a transaction to be mined at `height`, for a coin of the Zcash family.
///
/// ZMR: the variant is selected here, by network and height. ZMR's branch ids are
/// their own `BranchId` variants in the vendored crate, which `BranchId::for_height` can
/// never return (it walks Zcash's `UPGRADES_IN_ORDER`; the ZMR variants report no
/// network upgrade, by design).
///
/// ZEC: the upstream rule -- `BranchId::for_height` over the ZEC parameters
/// (`ZcashParams`), i.e. the very selection `zcash_primitives` uses.
pub fn branch_id_for(coin: ZcashCoin, network: Network, height: u32) -> BranchId {
    match coin {
        ZcashCoin::Zecnero => branch_at_height(network, height),
        ZcashCoin::Zcash => match network {
            Network::Mainnet => BranchId::for_height(&MAIN_NETWORK, BlockHeight::from_u32(height)),
            Network::Testnet => BranchId::for_height(&TEST_NETWORK, BlockHeight::from_u32(height)),
            // ZEC Regtest is unsupported; never reached via supported paths.
            Network::Regtest => BranchId::for_height(&TEST_NETWORK, BlockHeight::from_u32(height)),
        },
    }
}

/// The ZMR branch variant in force at `height` on `network`, selected from the
/// `ZecneroParams` Parameters schedule (`activation_height`) -- one source of truth, not a
/// per-network literal here: Nu6_3 (NU2) active -> ZmrNu2; else Nu6_1/Nu6_2 (NU1) active
/// -> ZmrNu1; else ZmrGenesis. Mainnet: ZmrNu2 from height 1 (NU1 and NU2 active from 1,
/// spec A.6); Testnet: Genesis from 1, NU1 from TESTNET_NU1_HEIGHT, NU2 from
/// TESTNET_NU2_HEIGHT; Regtest: the node-configured heights as recorded by the sync
/// (unknown = never active; before the first one, ZmrGenesis, as the Testnet).
fn branch_at_height(network: Network, height: u32) -> BranchId {
    let p = ZecneroParams(network);
    let active = |nu: NetworkUpgrade| {
        p.activation_height(nu)
            .is_some_and(|a| height >= u32::from(a))
    };
    if active(NetworkUpgrade::Nu6_3) {
        BranchId::ZmrNu2
    } else if active(NetworkUpgrade::Nu6_1) || active(NetworkUpgrade::Nu6_2) {
        BranchId::ZmrNu1
    } else {
        BranchId::ZmrGenesis
    }
}

/// Every upgrade `ZecneroParams::activation_height` gives a height for (add new ones here).
const KNOWN_UPGRADES: &[NetworkUpgrade] = &[
    NetworkUpgrade::Overwinter,
    NetworkUpgrade::Sapling,
    NetworkUpgrade::Blossom,
    NetworkUpgrade::Heartwood,
    NetworkUpgrade::Canopy,
    NetworkUpgrade::Nu5,
    NetworkUpgrade::Nu6,
    NetworkUpgrade::Nu6_1,
    NetworkUpgrade::Nu6_2,
    NetworkUpgrade::Nu6_3,
];

/// The consensus branch ids this build signs with on `network` for `coin`: each with the
/// first height it applies from, in height order. Regtest's NU1 and NU2 (ZMR) are listed
/// only once the node's heights are known.
pub fn branch_schedule(coin: ZcashCoin, network: Network) -> Vec<(u32, BranchId)> {
    let heights: Vec<u32> = match coin {
        ZcashCoin::Zecnero => {
            let p = network.params();
            let mut h: Vec<u32> = std::iter::once(1)
                .chain(
                    KNOWN_UPGRADES
                        .iter()
                        .filter_map(|nu| p.activation_height(*nu))
                        .map(u32::from),
                )
                .collect();
            h.sort_unstable();
            h.dedup();
            h
        }
        ZcashCoin::Zcash => {
            // Every upgrade the ZEC parameters give a height for (mainnet or testnet table).
            let z = ZcashParams::new(ZcashCoin::Zcash, network);
            let mut h: Vec<u32> = std::iter::once(1)
                .chain(
                    KNOWN_UPGRADES
                        .iter()
                        .filter_map(|nu| z.activation_height(*nu))
                        .map(u32::from),
                )
                .collect();
            h.sort_unstable();
            h.dedup();
            h
        }
    };
    let mut out: Vec<(u32, BranchId)> = vec![];
    for h in heights {
        let b = branch_id_for(coin, network, h);
        if out.last().map(|(_, last)| *last) != Some(b) {
            out.push((h, b));
        }
    }
    out
}

/// The name of the upgrade that introduced consensus branch `id`, as the coin spells it:
/// ZMR's own three (Genesis/NU1/NU2); for ZEC the upstream upgrade names.
pub fn upgrade_name(coin: ZcashCoin, id: u32) -> Option<&'static str> {
    match coin {
        ZcashCoin::Zecnero => match id {
            ZECNERO_BRANCH_ID => Some("Genesis"),
            ZECNERO_NU1_BRANCH_ID => Some("NU1"),
            ZECNERO_NU2_BRANCH_ID => Some("NU2"),
            _ => None,
        },
        ZcashCoin::Zcash => match id {
            0xc8e7_1055 => Some("NU6"),
            0x4dec_4df0 => Some("NU6.1"),
            0x5437_f330 => Some("NU6.2"),
            0x37a5_165b => Some("NU6.3"),
            0x7719_0ad9 => Some("NU7"),
            _ => None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vendored_constants_are_zecnero() {
        let _g = REGTEST_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        check_linked_constants().unwrap();
        assert_eq!(u32::from(branch_id_for(ZcashCoin::Zecnero, Network::Testnet, 5000)), 0x01524D5A);
        assert_eq!(u32::from(branch_id_for(ZcashCoin::Zecnero, Network::Regtest, 1)), 0x01524D5A);
        let r = Network::Regtest.params();
        assert_eq!(r.b58_pubkey_address_prefix(), [0x19, 0xC4]);
        assert_eq!(r.b58_secret_key_prefix(), [0xEF]);
        assert_eq!(r.coin_type(), 1);
        // The ZMR variants sit on the same fixed post-NU6.2 Orchard circuit.
        assert_eq!(
            BranchId::ZmrGenesis.orchard_protocol_revision(),
            Some(OrchardProtocolRevision::V2)
        );
    }

    #[test]
    fn orchard_only_from_nu1() {
        let _g = REGTEST_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert!(Network::Mainnet.orchard_at(1));
        assert!(!Network::Testnet.orchard_at(TESTNET_NU1_HEIGHT - 1));
        assert!(Network::Testnet.orchard_at(TESTNET_NU1_HEIGHT));
        assert!(Network::Testnet.orchard_at(TESTNET_NU1_HEIGHT + 1_000));
        set_regtest_nu1_height(None);
        assert!(
            !Network::Regtest.orchard_at(1_000_000),
            "no NU1 on the node: no Orchard"
        );
        set_regtest_nu1_height(Some(130));
        assert!(!Network::Regtest.orchard_at(129));
        assert!(Network::Regtest.orchard_at(130));
        set_regtest_nu1_height(None);
    }

    /// Orchard only (API v4.4): Mainnet from block 1, the Testnet from NU2, Regtest from the
    /// node's NU2 height. A Sapling Spend or Output allowed at or above that height, or refused
    /// below it, fails here.
    #[test]
    fn sapling_until_nu2() {
        let _g = REGTEST_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for h in [1, 2, 1_000_000] {
            assert!(!Network::Mainnet.sapling_allowed_at(h), "Mainnet {h}");
        }
        assert_eq!(Network::Mainnet.orchard_only_height(), Some(1));
        let t = Network::Testnet;
        assert_eq!(t.orchard_only_height(), Some(TESTNET_NU2_HEIGHT));
        assert_eq!(t.nu2_height(), Some(TESTNET_NU2_HEIGHT));
        for h in [1, TESTNET_NU1_HEIGHT, TESTNET_NU2_HEIGHT - 1] {
            assert!(t.sapling_allowed_at(h), "Testnet {h}");
        }
        for h in [
            TESTNET_NU2_HEIGHT,
            TESTNET_NU2_HEIGHT + 1,
            TESTNET_NU2_HEIGHT + 1_000_000,
        ] {
            assert!(!t.sapling_allowed_at(h), "Testnet {h}");
        }
        // Regtest: Sapling at every height while the node has no NU2; below it once it has.
        set_regtest_nu2_height(None);
        assert_eq!(Network::Regtest.orchard_only_height(), None);
        assert!(Network::Regtest.sapling_allowed_at(1_000_000));
        set_regtest_nu2_height(Some(160));
        assert_eq!(regtest_nu2_height(), Some(160));
        assert!(Network::Regtest.sapling_allowed_at(159));
        assert!(!Network::Regtest.sapling_allowed_at(160));
        // A Sapling transaction built before Orchard only expires below it; none from it.
        assert_eq!(CoinPolicy::new(ZcashCoin::Zecnero, Network::Regtest).sapling_expiry(100, 140), Some(140));
        assert_eq!(CoinPolicy::new(ZcashCoin::Zecnero, Network::Regtest).sapling_expiry(130, 170), Some(159));
        assert_eq!(CoinPolicy::new(ZcashCoin::Zecnero, Network::Regtest).sapling_expiry(159, 199), Some(159));
        assert_eq!(CoinPolicy::new(ZcashCoin::Zecnero, Network::Regtest).sapling_expiry(160, 200), None);
        assert_eq!(
            CoinPolicy::new(ZcashCoin::Zecnero, t).sapling_expiry(TESTNET_NU2_HEIGHT - 10, TESTNET_NU2_HEIGHT + 30),
            Some(TESTNET_NU2_HEIGHT - 1)
        );
        assert_eq!(
            CoinPolicy::new(ZcashCoin::Zecnero, t).sapling_expiry(TESTNET_NU2_HEIGHT, TESTNET_NU2_HEIGHT + 40),
            None
        );
        assert_eq!(CoinPolicy::new(ZcashCoin::Zecnero, Network::Mainnet).sapling_expiry(1, 41), None);
        set_regtest_nu2_height(None);
        assert_eq!(CoinPolicy::new(ZcashCoin::Zecnero, Network::Regtest).sapling_expiry(160, 200), Some(200));
        // The vendored constant and the wallet's agree on Mainnet's coin type.
        assert_eq!(
            ZecneroParams(Network::Mainnet).coin_type(),
            MAINNET_COIN_TYPE
        );
        assert_eq!(Network::Mainnet.coin_type(), 8733);
    }

    #[test]
    fn branch_id_per_height() {
        let _g = REGTEST_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let b = |n: Network, h: u32| u32::from(branch_id_for(ZcashCoin::Zecnero, n, h));
        // Mainnet: Zecnero's own schedule, NU2 from block 1 (`mainnet_signs_nu2_from_height_1`).
        let mainnet = ZECNERO_NU2_BRANCH_ID;
        assert_eq!(
            b(Network::Mainnet, 1),
            mainnet,
            "Mainnet is NU2 from height 1"
        );
        assert_eq!(b(Network::Mainnet, 1_000_000), mainnet);
        // Testnet: Genesis below NU1, NU1 up to NU2 - 1, NU2 at and above.
        assert_eq!(TESTNET_NU1_HEIGHT, 16_529);
        const { assert!(TESTNET_NU2_HEIGHT > TESTNET_NU1_HEIGHT) };
        assert_eq!(b(Network::Testnet, 1), ZECNERO_BRANCH_ID);
        assert_eq!(
            b(Network::Testnet, TESTNET_NU1_HEIGHT - 1),
            ZECNERO_BRANCH_ID
        );
        assert_eq!(
            b(Network::Testnet, TESTNET_NU1_HEIGHT),
            ZECNERO_NU1_BRANCH_ID
        );
        assert_eq!(
            b(Network::Testnet, TESTNET_NU2_HEIGHT - 1),
            ZECNERO_NU1_BRANCH_ID
        );
        assert_eq!(
            b(Network::Testnet, TESTNET_NU2_HEIGHT),
            ZECNERO_NU2_BRANCH_ID
        );
        assert_eq!(
            b(Network::Testnet, TESTNET_NU2_HEIGHT + 1_000_000),
            ZECNERO_NU2_BRANCH_ID
        );
        // Regtest: the node's heights; unknown means never.
        set_regtest_nu1_height(None);
        set_regtest_nu2_height(None);
        assert_eq!(b(Network::Regtest, 10_000), ZECNERO_BRANCH_ID);
        set_regtest_nu1_height(Some(150));
        assert_eq!(
            (b(Network::Regtest, 149), b(Network::Regtest, 150)),
            (ZECNERO_BRANCH_ID, ZECNERO_NU1_BRANCH_ID)
        );
        assert_eq!(Network::Regtest.shielded_only_height(), Some(150));
        // No expiry crosses the switch.
        assert_eq!(CoinPolicy::new(ZcashCoin::Zecnero, Network::Regtest).expiry_for(140, false), Some(149));
        assert_eq!(
            CoinPolicy::new(ZcashCoin::Zecnero, Network::Regtest).expiry_for(150, false),
            Some(150 + EXPIRY_DELTA)
        );
        assert_eq!(
            branch_schedule(ZcashCoin::Zecnero, Network::Regtest),
            [(1, BranchId::ZmrGenesis), (150, BranchId::ZmrNu1)]
        );
        // Regtest NU2 ("NU6.3"): NU1 below it, NU2 from it; no expiry crosses it either.
        set_regtest_nu2_height(Some(170));
        assert_eq!(
            (
                b(Network::Regtest, 150),
                b(Network::Regtest, 169),
                b(Network::Regtest, 170)
            ),
            (
                ZECNERO_NU1_BRANCH_ID,
                ZECNERO_NU1_BRANCH_ID,
                ZECNERO_NU2_BRANCH_ID
            )
        );
        assert_eq!(CoinPolicy::new(ZcashCoin::Zecnero, Network::Regtest).expiry_for(160, false), Some(169));
        assert_eq!(
            CoinPolicy::new(ZcashCoin::Zecnero, Network::Regtest).expiry_for(170, false),
            Some(170 + EXPIRY_DELTA)
        );
        assert_eq!(
            branch_schedule(ZcashCoin::Zecnero, Network::Regtest),
            [
                (1, BranchId::ZmrGenesis),
                (150, BranchId::ZmrNu1),
                (170, BranchId::ZmrNu2)
            ]
        );
        set_regtest_nu2_height(None);
        set_regtest_nu1_height(None);
        assert_eq!(
            branch_schedule(ZcashCoin::Zecnero, Network::Regtest),
            [(1, BranchId::ZmrGenesis)]
        );
        // What this build signs Mainnet with: one branch from block 1, never the Genesis one.
        assert_eq!(
            branch_schedule(ZcashCoin::Zecnero, Network::Mainnet),
            [(1, branch_id_for(ZcashCoin::Zecnero, Network::Mainnet, 1))]
        );
        assert_eq!(
            branch_schedule(ZcashCoin::Zecnero, Network::Testnet),
            [
                (1, BranchId::ZmrGenesis),
                (TESTNET_NU1_HEIGHT, BranchId::ZmrNu1),
                (TESTNET_NU2_HEIGHT, BranchId::ZmrNu2)
            ]
        );
        assert_eq!(
            (
                upgrade_name(ZcashCoin::Zecnero, ZECNERO_BRANCH_ID),
                upgrade_name(ZcashCoin::Zecnero, ZECNERO_NU1_BRANCH_ID),
                upgrade_name(ZcashCoin::Zecnero, ZECNERO_NU2_BRANCH_ID)
            ),
            (Some("Genesis"), Some("NU1"), Some("NU2"))
        );
        assert!(
            is_zecnero_branch(0x0152_4D5A)
                && is_zecnero_branch(0x0252_4D5A)
                && is_zecnero_branch(0x0352_4D5A)
        );
        // Zcash's ids for the same variants are not Zecnero's.
        assert!(
            !is_zecnero_branch(0xc8e7_1055)
                && !is_zecnero_branch(0x37a5_165b)
                && !is_zecnero_branch(0x0452_4D5A)
        );
    }

    /// Mainnet signs with NU2's branch id at every height from block 1 (Zecnero spec §6,
    /// 2026.1.2); a build that would start Mainnet under NU1 or the Genesis branch refuses to run.
    /// Zecnero Mainnet's Parameters schedule is Zecnero's own, not the vendored Zcash
    /// table: everything through NU2 active from height 1, no NU7 (the ZEC coin's
    /// `ZcashParams` serves the upstream Zcash table instead).
    #[test]
    fn zmr_mainnet_schedule_is_its_own_not_zcash() {
        let m = ZecneroParams(Network::Mainnet);
        for nu in [
            NetworkUpgrade::Overwinter,
            NetworkUpgrade::Sapling,
            NetworkUpgrade::Blossom,
            NetworkUpgrade::Heartwood,
            NetworkUpgrade::Canopy,
            NetworkUpgrade::Nu5,
            NetworkUpgrade::Nu6,
            NetworkUpgrade::Nu6_1,
            NetworkUpgrade::Nu6_2,
            NetworkUpgrade::Nu6_3,
        ] {
            assert_eq!(m.activation_height(nu), Some(BlockHeight::from_u32(1)), "{nu:?}");
        }
        assert_eq!(m.activation_height(NetworkUpgrade::Nu7), None);
        // The vendored Zcash table (the ZEC coin's) still has its own heights.
        let z = ZcashParams::new(ZcashCoin::Zcash, Network::Mainnet);
        assert_eq!(
            z.activation_height(NetworkUpgrade::Nu6_3),
            Some(BlockHeight::from_u32(3_428_143))
        );
        assert_eq!(
            z.activation_height(NetworkUpgrade::Nu7),
            Some(BlockHeight::from_u32(3_543_405))
        );
        // The selection follows the schedule.
        assert_eq!(branch_id_for(ZcashCoin::Zecnero, Network::Mainnet, 1), BranchId::ZmrNu2);
    }

    #[test]
    fn mainnet_signs_nu2_from_height_1() {
        assert_eq!(branch_id_for(ZcashCoin::Zecnero, Network::Mainnet, 1), BranchId::ZmrNu2);
        assert_eq!(branch_schedule(ZcashCoin::Zecnero, Network::Mainnet), [(1, BranchId::ZmrNu2)]);
        check_mainnet_branch(ZECNERO_NU2_BRANCH_ID).unwrap();
        for id in [ZECNERO_NU1_BRANCH_ID, ZECNERO_BRANCH_ID, 0xc8e7_1055] {
            let e = check_mainnet_branch(id).unwrap_err().to_string();
            assert!(e.contains("not NU2's 0x03524d5a"), "{id:#010x}: {e}");
        }
    }

    /// NU2 at the Testnet boundary and on Mainnet: the wallet selects the ZMR
    /// branch variants itself (see `branch_at_height`), Mainnet under NU2 from
    /// height 1, and the transaction version stays 5 (zcash_primitives would
    /// suggest 6 for the Zcash `Nu6_3` variant ZMR never uses).
    #[test]
    fn nu2_heights_and_tx_version() {
        // Zecnero's own schedule on both networks (the vendored Zcash table is
        // the ZEC coin's schedule only). `branch_id_per_height` covers the
        // selection itself.
        assert_eq!(Network::Testnet.nu2_height(), Some(TESTNET_NU2_HEIGHT));
        assert_eq!(Network::Mainnet.nu2_height(), Some(1));
        for (n, height) in [
            (Network::Testnet, TESTNET_NU2_HEIGHT - 1),
            (Network::Testnet, TESTNET_NU2_HEIGHT),
            (Network::Mainnet, 1),
            (Network::Mainnet, 1_000_000),
        ] {
            assert!(
                TX_VERSION.valid_in_branch(branch_id_for(ZcashCoin::Zecnero, n, height)),
                "{n} {height}"
            );
        }
        assert_eq!(TX_VERSION, TxVersion::V5);
        // zcash_primitives suggests v6 for Zcash's Nu6_3: the reason the wallet pins v5.
        assert_eq!(
            TxVersion::suggested_for_branch(BranchId::Nu6_3),
            TxVersion::V6,
            "why the builders set v5"
        );
        // Every ZMR variant sits on the same fixed post-NU6.2 Orchard circuit.
        assert_eq!(
            BranchId::ZmrNu2.orchard_protocol_revision(),
            BranchId::ZmrNu1.orchard_protocol_revision()
        );
    }

    #[test]
    fn shielded_only_heights_and_expiry() {
        let _g = REGTEST_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        assert!(Network::Mainnet.shielded_only_at(1));
        assert!(!Network::Regtest.shielded_only_at(1_000_000));
        let a = TESTNET_SHIELDED_ONLY_HEIGHT.expect("set");
        let t = Network::Testnet;
        assert!(!t.shielded_only_at(a - 1) && t.shielded_only_at(a));
        // Far from activation: the usual 40 blocks, with or without transparent outputs.
        assert_eq!(CoinPolicy::new(ZcashCoin::Zecnero, t).expiry_for(1000, true), Some(1000 + EXPIRY_DELTA));
        assert_eq!(CoinPolicy::new(ZcashCoin::Zecnero, t).expiry_for(1000, false), Some(1000 + EXPIRY_DELTA));
        // Within 40 blocks of activation, a transparent payment expires just before it.
        assert_eq!(CoinPolicy::new(ZcashCoin::Zecnero, t).expiry_for(a - 10, true), Some(a - 1));
        assert_eq!(CoinPolicy::new(ZcashCoin::Zecnero, t).expiry_for(a - 1, true), Some(a - 1));
        // Without transparent outputs, still never across NU1's branch change.
        assert_eq!(CoinPolicy::new(ZcashCoin::Zecnero, t).expiry_for(a - 10, false), Some(a - 1));
        // Nor across NU2's.
        assert_eq!(
            CoinPolicy::new(ZcashCoin::Zecnero, t).expiry_for(TESTNET_NU2_HEIGHT - 10, false),
            Some(TESTNET_NU2_HEIGHT - 1)
        );
        assert_eq!(
            CoinPolicy::new(ZcashCoin::Zecnero, t).expiry_for(TESTNET_NU2_HEIGHT, false),
            Some(TESTNET_NU2_HEIGHT + EXPIRY_DELTA)
        );
        // At and after activation: no transparent outputs at all.
        assert_eq!(CoinPolicy::new(ZcashCoin::Zecnero, t).expiry_for(a, true), None);
        assert_eq!(CoinPolicy::new(ZcashCoin::Zecnero, t).expiry_for(a + 5, false), Some(a + 5 + EXPIRY_DELTA));
        assert_eq!(CoinPolicy::new(ZcashCoin::Zecnero, Network::Mainnet).expiry_for(7, true), None);
        set_regtest_nu1_height(None);
        assert_eq!(
            CoinPolicy::new(ZcashCoin::Zecnero, Network::Regtest).expiry_for(7, true),
            Some(7 + EXPIRY_DELTA)
        );
    }
}

/// First-slice tests: the ZEC (Zcash family) parameter values, pinned against
/// the vendored pristine upstream `zcash_protocol` tables. ZMR behaviour is
/// covered by the existing suite (unchanged).
#[cfg(test)]
mod zcash_coin_tests {
    use super::*;

    #[test]
    fn zec_mainnet_constants_match_upstream() {
        check_coin_constants(ZcashCoin::Zcash).unwrap();
        let c = ZcashParams::new(ZcashCoin::Zcash, Network::Mainnet);
        assert_eq!(c.hrp_unified_address(), "u");
        assert_eq!(c.hrp_sapling_payment_address(), "zs");
        assert_eq!(c.hrp_sapling_extended_full_viewing_key(), "zxviews");
        assert_eq!(c.hrp_sapling_extended_spending_key(), "secret-extended-key-main");
        assert_eq!(c.hrp_tex_address(), "tex");
        assert_eq!(c.hrp_unified_fvk(), "uview");
        assert_eq!(c.hrp_unified_ivk(), "uivk");
        assert_eq!(c.coin_type(), 133);
        assert_eq!(c.b58_pubkey_address_prefix(), [0x1c, 0xb8]);
        assert_eq!(c.b58_script_address_prefix(), [0x1c, 0xbd]);
        assert_eq!(c.b58_sprout_address_prefix(), [0x16, 0x9a]);
        assert_eq!(c.b58_secret_key_prefix(), [0x80]);
        // The same values the vendored MAIN_NETWORK reports.
        let v = MAIN_NETWORK;
        assert_eq!(v.hrp_unified_address(), c.hrp_unified_address());
        assert_eq!(v.coin_type(), c.coin_type());
        assert_eq!(v.b58_pubkey_address_prefix(), c.b58_pubkey_address_prefix());
    }

    #[test]
    fn zec_mainnet_heights_and_branches_match_upstream() {
        let c = ZcashParams::new(ZcashCoin::Zcash, Network::Mainnet);
        assert_eq!(
            c.activation_height(NetworkUpgrade::Nu6_3),
            Some(BlockHeight::from_u32(3_428_143))
        );
        assert_eq!(
            c.activation_height(NetworkUpgrade::Nu7),
            Some(BlockHeight::from_u32(3_543_405))
        );
        assert_eq!(
            c.activation_height(NetworkUpgrade::Sapling),
            Some(BlockHeight::from_u32(419_200))
        );
        assert_eq!(u32::from(BranchId::Nu6_3), 0x37a5_165b);
        assert_eq!(u32::from(BranchId::Nu7), 0x7719_0ad9);
        assert_eq!(c.activation_height(NetworkUpgrade::Nu8), Some(BlockHeight::from_u32(3_685_000)));
        assert_eq!(u32::from(BranchId::Nu8), 0x42e1_3092);
        assert_eq!(BranchId::try_from(0x42e1_3092), Ok(BranchId::Nu8));
        assert_eq!(BranchId::Nu6_2.orchard_protocol_revision(), Some(OrchardProtocolRevision::V2));
        assert_eq!(BranchId::Nu6_3.orchard_protocol_revision(), Some(OrchardProtocolRevision::V3));
        assert_eq!(BranchId::Nu7.orchard_protocol_revision(), Some(OrchardProtocolRevision::V3));
        assert_eq!(BranchId::Nu8.orchard_protocol_revision(), Some(OrchardProtocolRevision::V3));
    }

    #[test]
    fn zec_testnet_constants_and_heights_match_upstream() {
        let c = ZcashParams::new(ZcashCoin::Zcash, Network::Testnet);
        assert_eq!(c.hrp_unified_address(), "utest");
        assert_eq!(c.hrp_sapling_payment_address(), "ztestsapling");
        assert_eq!(c.coin_type(), 1);
        assert_eq!(c.b58_pubkey_address_prefix(), [0x1d, 0x25]);
        assert_eq!(
            c.activation_height(NetworkUpgrade::Nu6_3),
            Some(BlockHeight::from_u32(4_134_000))
        );
        assert_eq!(
            c.activation_height(NetworkUpgrade::Nu7),
            Some(BlockHeight::from_u32(4_465_026))
        );
        assert_eq!(
            c.activation_height(NetworkUpgrade::Nu8),
            Some(BlockHeight::from_u32(4_726_000))
        );
        let v = TEST_NETWORK;
        assert_eq!(v.hrp_unified_address(), c.hrp_unified_address());
        assert_eq!(v.coin_type(), c.coin_type());
    }

    #[test]
    fn zec_regtest_is_refused_and_zmr_is_unchanged() {
        let r = ZcashParams::new(ZcashCoin::Zcash, Network::Regtest);
        assert!(r.ensure_supported().is_err());
        assert!(ZcashParams::new(ZcashCoin::Zcash, Network::Mainnet).ensure_supported().is_ok());
        assert!(ZcashParams::new(ZcashCoin::Zcash, Network::Testnet).ensure_supported().is_ok());
        // ZMR: supported on all three networks and still the Zecnero constants.
        for n in [Network::Mainnet, Network::Testnet, Network::Regtest] {
            let z = ZcashParams::new(ZcashCoin::Zecnero, n);
            assert!(z.ensure_supported().is_ok());
            assert_eq!(z.constant_values().hrp_unified_address, ZecneroParams(n).hrp_unified_address());
        }
        // ZMR check passes through the coin guard unchanged.
        check_coin_constants(ZcashCoin::Zecnero).unwrap();
    }

    #[test]
    fn zmr_policy_is_unchanged() {
        let _g = REGTEST_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for n in [Network::Mainnet, Network::Testnet, Network::Regtest] {
            let p = CoinPolicy::new(ZcashCoin::Zecnero, n);
            assert_eq!(p.coinbase_maturity(), COINBASE_MATURITY);
            assert_eq!(p.shielded_only_height(), n.shielded_only_height());
            assert_eq!(p.orchard_only_height(), n.orchard_only_height());
            assert_eq!(p.orchard_from_height(), n.nu1_height());
            assert_eq!(p.expiry_delta(1_000), EXPIRY_DELTA);
            // v5 on every ZMR branch, and the version chosen is valid there.
            for b in [BranchId::ZmrGenesis, BranchId::ZmrNu1, BranchId::ZmrNu2] {
                assert_eq!(p.tx_version_for_branch(b), TX_VERSION);
                assert!(p.tx_version_for_branch(b).valid_in_branch(b));
            }
        }
        let t = CoinPolicy::new(ZcashCoin::Zecnero, Network::Testnet);
        let a = TESTNET_SHIELDED_ONLY_HEIGHT.unwrap();
        assert_eq!(t.expiry_for(1_000, true), Some(1_000 + EXPIRY_DELTA));
        assert_eq!(t.expiry_for(a - 10, true), Some(a - 1));
        assert_eq!(t.expiry_for(a, true), None);
        assert_eq!(t.sapling_expiry(TESTNET_NU2_HEIGHT - 10, TESTNET_NU2_HEIGHT + 30), Some(TESTNET_NU2_HEIGHT - 1));
        assert_eq!(t.sapling_expiry(TESTNET_NU2_HEIGHT, TESTNET_NU2_HEIGHT + 40), None);
    }

    #[test]
    fn zec_policy_follows_upstream() {
        // No ZMR-only rules on ZEC: Sapling is not capped, no shielded-only rule.
        for n in [Network::Mainnet, Network::Testnet] {
            let p = CoinPolicy::new(ZcashCoin::Zcash, n);
            assert_eq!(p.shielded_only_height(), None);
            assert_eq!(p.orchard_only_height(), None);
            assert_eq!(p.coinbase_maturity(), 100);
            assert_eq!(p.sapling_expiry(1_000, 1_040), Some(1_040));
            assert!(p.orchard_at(10_000_000));
            assert!(!p.orchard_at(1));
        }
        // Mainnet: Sapling from 419,200; Orchard from Nu5 1,687,104; tx v5 through
        // Nu6.2, v6 from Nu6.3; expiry delta 40 -> 120 from NU7.
        let m = CoinPolicy::new(ZcashCoin::Zcash, Network::Mainnet);
        assert_eq!(m.sapling_from_height(), Some(419_200));
        assert!(!m.sapling_allowed_at(419_199));
        assert!(m.sapling_allowed_at(419_200));
        assert_eq!(m.orchard_from_height(), Some(1_687_104));
        assert!(!m.orchard_at(1_687_103));
        assert!(m.orchard_at(1_687_104));
        assert_eq!(m.tx_version(1_687_104), TxVersion::V5);
        assert_eq!(m.tx_version(3_428_143), TxVersion::V6);
        assert_eq!(m.expiry_delta(3_428_142), 40);
        assert_eq!(m.expiry_delta(3_428_143), 40);
        assert_eq!(m.expiry_delta(3_543_405), 120);
        // The chosen version is valid in its branch.
        for h in [1_687_104u32, 3_428_142, 3_428_143, 3_543_405, 3_685_000, 3_700_000] {
            let b = branch_id_for(ZcashCoin::Zcash, Network::Mainnet, h);
            assert!(m.tx_version_for_branch(b).valid_in_branch(b), "height {h}");
        }
    }
}
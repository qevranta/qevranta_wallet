//! Orchard: ZIP-32 keys, unified addresses (ZIP-316), note records and the note
//! commitment tree.
//!
//! Keys: one Orchard account per wallet, `m_Orchard/32'/coin_type'/0'` (coin type 1 on
//! Testnet and Regtest, 8733 on Mainnet), from the same BIP-39 seed as the transparent and
//! Sapling keys. Change goes to the account's internal-scope address.
//!
//! Tree and witnesses: the wallet keeps the Orchard note commitment tree as an
//! `incrementalmerkletree` frontier and one incremental witness per unspent note, exactly
//! as it does for Sapling. Both live in the same scan checkpoints (see `sapling::ScanPoint`),
//! so a reorg rewinds the two pools together to the same block. Proofs are made under the
//! fixed post-NU6.2 circuit: `params::check_linked_constants` refuses to run otherwise.

use incrementalmerkletree::frontier::CommitmentTree;
use incrementalmerkletree::witness::IncrementalWitness;
use orchard::keys::{
    FullViewingKey, IncomingViewingKey, OutgoingViewingKey, Scope, SpendAuthorizingKey, SpendingKey,
};
use orchard::note::{NoteVersion, RandomSeed, Rho};
use orchard::tree::MerkleHashOrchard;
use orchard::value::NoteValue;
use orchard::{Address, Note};
use serde::{Deserialize, Serialize};
use zcash_address::unified::{self, Container, Encoding};
use zcash_primitives::merkle_tree::{
    read_commitment_tree, read_incremental_witness, write_commitment_tree,
    write_incremental_witness,
};
use zcash_protocol::consensus::{NetworkConstants, Parameters};

use crate::error::{Result, WalletError};
use crate::params::{Network, ZcashCoin, ZcashParams};

pub type OrchardTree = CommitmentTree<MerkleHashOrchard, 32>;
pub type OrchardWitness = IncrementalWitness<MerkleHashOrchard, 32>;

/// The Ironwood pool (NU6.3) reuses the Orchard protocol's tree: the same
/// `MerkleHashOrchard` and depth (ZIP 229: the Action encoding and proof are
/// reused unchanged; ZIP 258: capacity is `2^MerkleDepth^Orchard`). It is a
/// *separate* pool with its own note commitment tree, anchor and nullifier set,
/// so these are a distinct instance, never shared with the Orchard tree.
/// Notes in it carry `note_version == 3`; Orchard notes are 2.
pub type IronwoodTree = CommitmentTree<MerkleHashOrchard, 32>;
pub type IronwoodWitness = IncrementalWitness<MerkleHashOrchard, 32>;

// ----------------------------------------------------------------------------- keys

pub struct OrchardKeys {
    sk: SpendingKey,
    pub fvk: FullViewingKey,
}

impl OrchardKeys {
    /// ZIP-32 `m_Orchard/32'/coin_type'/0'`.
    pub fn from_seed(coin: ZcashCoin, network: Network, seed: &[u8]) -> Result<OrchardKeys> {
        let sk = SpendingKey::from_zip32_seed(
            seed,
            ZcashParams::new(coin, network).coin_type(),
            zip32::AccountId::ZERO,
        )
            .map_err(|e| WalletError::Internal(format!("orchard zip32: {e:?}")))?;
        let fvk = FullViewingKey::from(&sk);
        Ok(OrchardKeys { sk, fvk })
    }

    pub fn ask(&self) -> SpendAuthorizingKey {
        SpendAuthorizingKey::from(&self.sk)
    }

    /// The external address at diversifier index `j` (every index is valid for Orchard).
    pub fn address(&self, j: u128) -> Result<Address> {
        let idx = zip32::DiversifierIndex::try_from(j)
            .map_err(|_| WalletError::Internal("diversifier index".into()))?;
        Ok(self.fvk.address_at(idx, Scope::External))
    }

    /// The change (internal-scope) address.
    pub fn change_address(&self) -> Address {
        self.fvk.address_at(0u32, Scope::Internal)
    }

    pub fn ovk(&self, scope: Scope) -> OutgoingViewingKey {
        self.fvk.to_ovk(scope)
    }
}

/// Viewing keys for the scan: external and internal IVKs.
pub fn ivks(fvk: &FullViewingKey) -> [IncomingViewingKey; 2] {
    [fvk.to_ivk(Scope::External), fvk.to_ivk(Scope::Internal)]
}

// ----------------------------------------------------------------------------- addresses

/// A unified address (ZIP-316) with an Orchard receiver and, when given, Sapling and P2PKH
/// receivers. HRP from the coin's constants (`nu` / `nutest` / `nuregtest` for ZMR,
/// `u` / `utest` for ZEC).
pub fn encode_unified(
    coin: ZcashCoin,
    network: Network,
    orchard: &Address,
    sapling: Option<&sapling::PaymentAddress>,
    p2pkh: Option<[u8; 20]>,
) -> Result<String> {
    let mut items = vec![unified::Uitem::Data(unified::Receiver::Orchard(
        orchard.to_raw_address_bytes(),
    ))];
    if let Some(s) = sapling {
        items.push(unified::Uitem::Data(unified::Receiver::Sapling(
            s.to_bytes(),
        )));
    }
    if let Some(h) = p2pkh {
        items.push(unified::Uitem::Data(unified::Receiver::P2pkh(h)));
    }
    // Revision::R0 is the ZIP-316 revision every existing ZMR/ZEC address uses
    // (zcash_address 0.14 maps the nu/nutest/nuregtest/u/utest HRPs to R0); R2
    // is a future format this wallet does not emit.
    let ua = unified::Address::try_from_items(unified::Revision::R0, items)
        .map_err(|e| WalletError::Internal(format!("unified address: {e}")))?;
    // The wallet's HRP (ZMR: nu / nutest / nuregtest) via ZecneroParams, not
    // zcash_address's Zcash-keyed table; the container serialization stays
    // in the library (`encode_with_hrp`, the Qevranta seam).
    Ok(ua.encode_with_hrp(ZcashParams::new(coin, network).hrp_unified_address()))
}

/// The receivers of a decoded unified address that this wallet can pay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnifiedReceivers {
    pub orchard: Option<Address>,
    pub sapling: Option<sapling::PaymentAddress>,
    pub p2pkh: Option<[u8; 20]>,
    pub p2sh: Option<[u8; 20]>,
    /// The post-quantum P2SH receiver (ZIP 273, typecode 0x04, ZEC Revision 2 `tu`
    /// addresses). The wallet cannot spend it yet, so a sender must not pay it.
    pub pq_p2sh: Option<unified::PqP2shReceiver>,
}

/// The Revision 2 unified-address HRPs of a ZEC network: `tu` (transparent-including,
/// the only one with a PQ receiver) and `zu` (shielded-only). ZMR has no Revision 2
/// addresses and gets none of this work. `None` for ZMR and for ZEC Regtest (which the
/// wallet does not support; its HRPs are not in the constants).
fn r2_address_hrps(coin: ZcashCoin, network: Network) -> Option<(&'static str, &'static str)> {
    if coin != ZcashCoin::Zcash {
        return None;
    }
    Some(match network {
        Network::Mainnet => (
            zcash_address::constants::mainnet::HRP_UNIFIED_ADDRESS_R2_TI,
            zcash_address::constants::mainnet::HRP_UNIFIED_ADDRESS_R2,
        ),
        Network::Testnet => (
            zcash_address::constants::testnet::HRP_UNIFIED_ADDRESS_R2_TI,
            zcash_address::constants::testnet::HRP_UNIFIED_ADDRESS_R2,
        ),
        Network::Regtest => (
            zcash_address::constants::regtest::HRP_UNIFIED_ADDRESS_R2_TI,
            zcash_address::constants::regtest::HRP_UNIFIED_ADDRESS_R2,
        ),
    })
}

/// Decodes a Revision 2 ZEC address of `network` (HRP `tu` or `zu`) and returns its
/// receivers. `Ok(None)`: not an R2 address of this network (the caller falls through).
/// A `tu`/`zu` string that fails to decode is `InvalidAddress` with the parser's reason
/// (for example a PQ receiver beside a P2PKH one).
fn decode_r2_address(
    coin: ZcashCoin,
    network: Network,
    s: &str,
) -> Result<Option<UnifiedReceivers>> {
    let Some((ti, sh)) = r2_address_hrps(coin, network) else {
        return Ok(None);
    };
    let lower = s.to_ascii_lowercase();
    let hrp = if lower.strip_prefix(ti).is_some_and(|r| r.starts_with('1')) {
        ti
    } else if lower.strip_prefix(sh).is_some_and(|r| r.starts_with('1')) {
        sh
    } else {
        return Ok(None);
    };
    let (_revision, ua) = unified::Address::decode_with_hrp(hrp, s)
        .map_err(|e| WalletError::InvalidAddress(format!("{s}: {e}")))?;
    assert_eq!(ua.revision(), unified::Revision::R2);
    let mut r = UnifiedReceivers {
        orchard: None,
        sapling: None,
        p2pkh: None,
        p2sh: None,
        pq_p2sh: None,
    };
    for item in ua.items() {
        match item {
            unified::Receiver::Orchard(b) => {
                r.orchard = Some(
                    Option::from(Address::from_raw_address_bytes(&b)).ok_or_else(|| {
                        WalletError::InvalidAddress(format!("{s}: invalid Orchard receiver"))
                    })?,
                )
            }
            unified::Receiver::Sapling(b) => {
                r.sapling = Some(sapling::PaymentAddress::from_bytes(&b).ok_or_else(|| {
                    WalletError::InvalidAddress(format!("{s}: invalid Sapling receiver"))
                })?)
            }
            unified::Receiver::P2pkh(h) => r.p2pkh = Some(h),
            unified::Receiver::P2sh(h) => r.p2sh = Some(h),
            unified::Receiver::PqP2sh(p) => r.pq_p2sh = Some(p),
            unified::Receiver::Unknown { .. } => {}
        }
    }
    Ok(Some(r))
}

/// Decodes a unified address of `coin` on `network`. `Ok(None)`: not a unified address at
/// all. A unified address of another network is `WrongNetwork`; the other coin's
/// unified addresses are refused (the HRPs never collide, so the detection is clean).
pub fn decode_unified(
    coin: ZcashCoin,
    network: Network,
    s: &str,
) -> Result<Option<UnifiedReceivers>> {
    let s = s.trim();
    // The decode returns (NetworkType, Revision, Address). Existing ZMR and ZEC
    // unified addresses are all Revision::R0; bind and ignore the revision for
    // now (a non-R0 revision means a format this wallet cannot interpret, but
    // decode already failed for those HRPs before reaching here).
    // ZMR's own HRPs are not in zcash_address's table, so the wallet's decode
    // goes through `decode_with_hrp` with its own HRP first; only a Zcash
    // address falls through to the crate's `decode` (to report WrongNetwork).
    let hrp = ZcashParams::new(coin, network).hrp_unified_address();
    if let Ok((_revision, ua)) = unified::Address::decode_with_hrp(hrp, s) {
        let mut r = UnifiedReceivers {
            orchard: None,
            sapling: None,
            p2pkh: None,
            p2sh: None,
            pq_p2sh: None,
        };
        for item in ua.items() {
            match item {
                unified::Receiver::Orchard(b) => {
                    r.orchard = Some(
                        Option::from(Address::from_raw_address_bytes(&b)).ok_or_else(|| {
                            WalletError::InvalidAddress(format!("{s}: invalid Orchard receiver"))
                        })?,
                    )
                }
                unified::Receiver::Sapling(b) => {
                    r.sapling = Some(sapling::PaymentAddress::from_bytes(&b).ok_or_else(|| {
                        WalletError::InvalidAddress(format!("{s}: invalid Sapling receiver"))
                    })?)
                }
                unified::Receiver::P2pkh(h) => r.p2pkh = Some(h),
                unified::Receiver::P2sh(h) => r.p2sh = Some(h),
                // A Revision 0 address with a PQ receiver decodes in the crate (ZIP 273
                // accepts it beside Orchard) but is never produced; report the receiver
                // rather than dropping it.
                unified::Receiver::PqP2sh(p) => r.pq_p2sh = Some(p),
                unified::Receiver::Unknown { .. } => {}
            }
        }
        return Ok(Some(r));
    }
    if let Some(r) = decode_r2_address(coin, network, s)? {
        return Ok(Some(r));
    }
    // Revision 2 ZEC addresses (`tu` with a PQ receiver, `zu` for shielded-only) use an HRP
    // the R0 decode above does not know; for ZMR (no R2 addresses) they are the wrong coin
    // and fall through to the refusal below.
    // Another ZMR network's unified address (nu/nutest/nuregtest under the
    // wrong network): refuse by name. Longest HRP first, so a nutest1... is
    // Testnet before Mainnet's shorter nu would match.
    // ZEC has no Regtest network, so Regtest is skipped for it: its mirror HRPs are the
    // Testnet ones and would misreport a Testnet address as Regtest.
    let lower_cross = s.to_ascii_lowercase();
    let networks: &[Network] = if coin == ZcashCoin::Zecnero {
        &[Network::Regtest, Network::Testnet, Network::Mainnet]
    } else {
        &[Network::Testnet, Network::Mainnet]
    };
    for &other in networks {
        // Full HRP, then the separator: `u` must not match `utest1...` as a prefix.
        let hrp = ZcashParams::new(coin, other).hrp_unified_address();
        let is_hrp = lower_cross
            .strip_prefix(hrp)
            .is_some_and(|rest| rest.starts_with('1'));
        if other != network && is_hrp {
            let found = match other {
                Network::Mainnet => "Mainnet",
                Network::Testnet => "Testnet",
                Network::Regtest => "Regtest",
            };
            return Err(WalletError::WrongNetwork {
                expected: network,
                found: found.into(),
            });
        }
    }
    // A Zcash unified address is never a Zecnero address, whatever the network:
    // for ZMR refuse the Zcash HRPs before the library's decode (which would
    // accept a same-network Zcash HRP, u1 on Mainnet, and let a send burn the
    // coins). For ZEC the u1/utest1 HRPs are the coin's own and were handled
    // by decode_with_hrp above; a leftover is another coin's or another
    // network's and falls through to the library decode for the report below.
    if coin == ZcashCoin::Zecnero {
        let lower_zcash = s.to_ascii_lowercase();
        for (hrp, what) in [
            ("tu", "a Zcash Revision 2 unified address"),
            ("zu", "a Zcash Revision 2 unified address"),
            ("tutest", "a Zcash Revision 2 unified address"),
            ("zutest", "a Zcash Revision 2 unified address"),
            ("turegtest", "a Zcash Revision 2 unified address"),
            ("zuregtest", "a Zcash Revision 2 unified address"),
            ("u", "a Zcash unified address"),
            ("utest", "a Zcash unified address"),
            ("uregtest", "a Zcash unified address"),
        ] {
            if lower_zcash.strip_prefix(hrp).is_some_and(|r| r.starts_with('1')) {
                return Err(WalletError::InvalidAddress(format!(
                    "{s} is {what}; Zecnero unified addresses start with nu1 (Mainnet), nutest1 or nuregtest1"
                )));
            }
        }
    }
    let (net, _revision, ua) = match unified::Address::decode(s) {
        Ok(x) => x,
        Err(_) => {
            // Zcash unified addresses (u1..., utest1..., uregtest1...) do not decode under the
            // vendored HRPs: say so instead of "invalid address".
            let lower = s.to_ascii_lowercase();
            if lower.starts_with("u1")
                || lower.starts_with("utest1")
                || lower.starts_with("uregtest1")
            {
                return Err(WalletError::InvalidAddress(format!(
                    "{s} is a Zcash unified address; Zecnero unified addresses start with nu1 (Mainnet), nutest1 or nuregtest1"
                )));
            }
            return Ok(None);
        }
    };
    let want = ZcashParams::new(coin, network).network_type();
    if net != want {
        let found = match net {
            zcash_protocol::consensus::NetworkType::Main => "Mainnet",
            zcash_protocol::consensus::NetworkType::Test => "Testnet",
            zcash_protocol::consensus::NetworkType::Regtest => "Regtest",
        };
        return Err(WalletError::WrongNetwork {
            expected: network,
            found: found.into(),
        });
    }
    let mut r = UnifiedReceivers {
        orchard: None,
        sapling: None,
        p2pkh: None,
        p2sh: None,
        pq_p2sh: None,
    };
    for item in ua.items() {
        match item {
            unified::Receiver::Orchard(b) => {
                r.orchard = Some(
                    Option::from(Address::from_raw_address_bytes(&b)).ok_or_else(|| {
                        WalletError::InvalidAddress(format!("{s}: invalid Orchard receiver"))
                    })?,
                )
            }
            unified::Receiver::Sapling(b) => {
                r.sapling = Some(sapling::PaymentAddress::from_bytes(&b).ok_or_else(|| {
                    WalletError::InvalidAddress(format!("{s}: invalid Sapling receiver"))
                })?)
            }
            unified::Receiver::P2pkh(h) => r.p2pkh = Some(h),
            unified::Receiver::P2sh(h) => r.p2sh = Some(h),
            unified::Receiver::PqP2sh(p) => r.pq_p2sh = Some(p),
            unified::Receiver::Unknown { .. } => {}
        }
    }
    Ok(Some(r))
}

/// A unified address with only this Orchard receiver (for showing Orchard recipients).
/// Errors rather than falling back to hex: hex must never be shown as an address.
pub fn encode_orchard_only(coin: ZcashCoin, network: Network, a: &Address) -> Result<String> {
    encode_unified(coin, network, a, None, None)
}

/// A ZEC Revision 2 (`tu`) unified address carrying an optional Orchard receiver and the
/// post-quantum P2SH receiver of the list at index `j`: `PqP2shReceivers::get(j)` is
/// the receiver of the address at that diversifier index, and no such address exists
/// at or beyond the end of the list (`None`). Callers issuing an address must omit
/// Orchard if the same Orchard receiver was ever displayed in another address (ZIP 333).
/// Fails for ZMR. A Sapling receiver is not permitted beside a PQ one (ZIP 273).
pub fn encode_pq_unified(
    coin: ZcashCoin,
    network: Network,
    orchard: Option<&Address>,
    sapling: Option<&sapling::PaymentAddress>,
    pq_receivers: &unified::PqP2shReceivers,
    j: usize,
) -> Result<String> {
    let (ti, _) = r2_address_hrps(coin, network)
        .ok_or_else(|| WalletError::InvalidAddress("post-quantum receivers are ZEC Revision 2 addresses only".into()))?;
    let pq = pq_receivers.get(j).ok_or_else(|| {
        WalletError::InvalidAddress(format!("no post-quantum receiver at index {j}"))
    })?;
    if sapling.is_some() {
        return Err(WalletError::InvalidAddress(
            "a Sapling receiver is not permitted beside a post-quantum P2SH receiver".into(),
        ));
    }
    let mut items = vec![unified::Uitem::Data(unified::Receiver::PqP2sh(pq))];
    if let Some(orchard) = orchard {
        items.push(unified::Uitem::Data(unified::Receiver::Orchard(orchard.to_raw_address_bytes())));
    }
    let ua = unified::Address::try_from_items(unified::Revision::R2, items)
        .map_err(|e| WalletError::InvalidAddress(format!("unified address: {e}")))?;
    Ok(ua.encode_with_hrp(ti))
}

// ----------------------------------------------------------------------------- notes

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct OrchardNoteRec {
    pub txid: String,
    pub action_index: u32,
    pub height: u32,
    pub value: u64,
    pub internal: bool,
    /// `Address::to_raw_address_bytes`, hex.
    pub recipient: String,
    /// 32 bytes, hex.
    pub rho: String,
    /// 32 bytes, hex.
    pub rseed: String,
    pub nullifier: String,
    pub memo: String,
    /// Serialized incremental witness, hex (empty once spent).
    pub witness: String,
    pub spent_in: Option<String>,
    pub spent_height: Option<u32>,
    /// The note plaintext version: 2 for an Orchard note (ZIP-212), 3 for an
    /// Ironwood note. Missing in an older file, which only ever held Orchard
    /// notes, so it defaults to V2.
    #[serde(default = "default_note_version")]
    pub note_version: u8,
}

fn default_note_version() -> u8 {
    2
}

fn corrupt(what: &str) -> WalletError {
    WalletError::CorruptWalletFile(format!("orchard note {what}"))
}

fn arr32(s: &str, what: &str) -> Result<[u8; 32]> {
    hex::decode(s)
        .ok()
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| corrupt(what))
}

impl OrchardNoteRec {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        txid: String,
        action_index: u32,
        height: u32,
        note: &Note,
        internal: bool,
        nf: [u8; 32],
        memo: &[u8; 512],
    ) -> Self {
        OrchardNoteRec {
            txid,
            action_index,
            height,
            value: note.value().inner(),
            internal,
            recipient: hex::encode(note.recipient().to_raw_address_bytes()),
            rho: hex::encode(note.rho().to_bytes()),
            rseed: hex::encode(note.rseed().as_bytes()),
            nullifier: hex::encode(nf),
            memo: hex::encode(memo),
            witness: String::new(),
            spent_in: None,
            spent_height: None,
            note_version: match note.version() {
                NoteVersion::V2 => 2,
                NoteVersion::V3 => 3,
            },
        }
    }

    /// Rebuilds the note with the version it was stored with: V2 for an
    /// Orchard note, V3 for an Ironwood note.
    pub fn note(&self) -> Result<Note> {
        let rb = hex::decode(&self.recipient).map_err(|_| corrupt("recipient"))?;
        let ra: [u8; 43] = rb.try_into().map_err(|_| corrupt("recipient"))?;
        let recipient: Address = Option::from(Address::from_raw_address_bytes(&ra))
            .ok_or_else(|| corrupt("recipient"))?;
        let rho: Rho = Option::from(Rho::from_bytes(&arr32(&self.rho, "rho")?))
            .ok_or_else(|| corrupt("rho"))?;
        let rseed: RandomSeed =
            Option::from(RandomSeed::from_bytes(arr32(&self.rseed, "rseed")?, &rho))
                .ok_or_else(|| corrupt("rseed"))?;
        let version = match self.note_version {
            2 => NoteVersion::V2,
            3 => NoteVersion::V3,
            _ => return Err(corrupt("version")),
        };
        let note: Note = Option::from(Note::from_parts(
            recipient,
            NoteValue::from_raw(self.value),
            rho,
            rseed,
            version,
        ))
        .ok_or_else(|| corrupt("parts"))?;
        Ok(note)
    }

    /// Rebuilds the incremental witness for this note (either pool: the witness
    /// type is the same `IncrementalWitness<MerkleHashOrchard, 32>`; only the
    /// tree it was grown in differs, and the witness bytes already record that).
    pub fn witness(&self) -> Result<OrchardWitness> {
        let b = hex::decode(&self.witness).map_err(|_| corrupt("witness"))?;
        read_incremental_witness::<MerkleHashOrchard, _, 32>(&b[..]).map_err(|_| corrupt("witness"))
    }
}

/// Hex helpers for the Ironwood pool's tree and witness. The encoding is the
/// same as Orchard's (same tree type), and the separate names keep the two
/// pools distinguishable at the call sites in the scan.
pub fn ironwood_tree_hex(t: &IronwoodTree) -> String {
    tree_hex(t)
}

pub fn ironwood_tree_from_hex(s: &str) -> Result<IronwoodTree> {
    tree_from_hex(s)
}

pub fn ironwood_witness_hex(w: &IronwoodWitness) -> String {
    witness_hex(w)
}

pub fn tree_hex(t: &OrchardTree) -> String {
    let mut v = vec![];
    write_commitment_tree(t, &mut v).expect("writing to a Vec cannot fail");
    hex::encode(v)
}

pub fn tree_from_hex(s: &str) -> Result<OrchardTree> {
    let b = hex::decode(s).map_err(|_| corrupt("tree"))?;
    read_commitment_tree::<MerkleHashOrchard, _, 32>(&b[..]).map_err(|_| corrupt("tree"))
}

pub fn witness_hex(w: &OrchardWitness) -> String {
    let mut v = vec![];
    write_incremental_witness(w, &mut v).expect("writing to a Vec cannot fail");
    hex::encode(v)
}

/// Hex of a tree root as zecnerod prints the Orchard `finalRoot` of `z_gettreestate`: the
/// serialized bytes in order. (Sapling's `finalRoot` is byte-reversed; Orchard's is not.)
pub fn root_rpc_hex(t: &OrchardTree) -> String {
    hex::encode(t.root().to_bytes())
}

/// Recovers `(recipient, value)` of every Orchard action of `bundle` with the first of `ovks`
/// that opens it; `None` for actions none of them opens.
pub fn recover_outputs<A: orchard::bundle::Authorization, V>(
    bundle: &orchard::Bundle<A, V>,
    ovks: &[OutgoingViewingKey],
) -> Vec<Option<(Address, u64, [u8; 512])>> {
    (0..bundle.actions().len())
        .map(|i| {
            ovks.iter()
                .find_map(|k| bundle.recover_output_with_ovk(i, k))
                .map(|(n, a, m)| (a, n.value().inner(), m))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ABANDON: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    use crate::params::ZcashCoin::{Zecnero as ZMR, Zcash as ZEC};

    #[test]
    fn orchard_keys_use_the_network_coin_type() {
        let seed = crate::keys::SeedPhrase::parse(ABANDON).unwrap().to_seed();
        for (net, coin) in [
            (Network::Testnet, 1u32),
            (Network::Regtest, 1),
            (Network::Mainnet, 8733),
        ] {
            let k = OrchardKeys::from_seed(ZMR, net, &seed[..]).unwrap();
            let manual =
                SpendingKey::from_zip32_seed(&seed[..], coin, zip32::AccountId::ZERO).unwrap();
            assert_eq!(k.sk.to_bytes(), manual.to_bytes(), "{net}");
        }
        let t = OrchardKeys::from_seed(ZMR, Network::Testnet, &seed[..]).unwrap();
        let m = OrchardKeys::from_seed(ZMR, Network::Mainnet, &seed[..]).unwrap();
        assert_ne!(t.sk.to_bytes(), m.sk.to_bytes());
        // Deterministic, and the change address is internal-scope.
        let t2 = OrchardKeys::from_seed(ZMR, Network::Testnet, &seed[..]).unwrap();
        assert_eq!(t.address(0).unwrap(), t2.address(0).unwrap());
        assert_eq!(
            t.fvk.scope_for_address(&t.change_address()),
            Some(Scope::Internal)
        );
        assert_eq!(
            t.fvk.scope_for_address(&t.address(5).unwrap()),
            Some(Scope::External)
        );
    }

    #[test]
    fn unified_address_roundtrip_and_network_checks() {
        let seed = [7u8; 64];
        let o = OrchardKeys::from_seed(ZMR, Network::Testnet, &seed).unwrap();
        let s = crate::sapling::SaplingKeys::from_seed(ZMR, Network::Testnet, &seed);
        let (_, sa) = s.address_from(0).unwrap();
        let oa = o.address(0).unwrap();
        for (net, hrp) in [
            (Network::Testnet, "nutest1"),
            (Network::Regtest, "nuregtest1"),
            (Network::Mainnet, "nu1"),
        ] {
            let ua = encode_unified(ZMR, net, &oa, Some(&sa), Some([3u8; 20])).unwrap();
            assert!(ua.starts_with(hrp), "{ua}");
            let r = decode_unified(ZMR, net, &ua).unwrap().unwrap();
            assert_eq!(r.orchard, Some(oa));
            assert_eq!(r.sapling, Some(sa));
            assert_eq!(r.p2pkh, Some([3u8; 20]));
        }
        let ua_t = encode_unified(ZMR, Network::Testnet, &oa, None, None).unwrap();
        assert!(matches!(
            decode_unified(ZMR, Network::Mainnet, &ua_t),
            Err(WalletError::WrongNetwork { .. })
        ));
        assert!(matches!(
            decode_unified(ZMR, Network::Testnet, "nmH2sBPxwa1KyUGqPf37WMsk9ZQrWM7uZ67"),
            Ok(None)
        ));
        // A Zcash Mainnet unified address (ZIP-316 test vector style prefix) is refused
        // by a Zecnero wallet.
        let zcash_ua = "u1l8xunezsvhq8fgzfl7404m450nwnd76zshscn6nfys7vyz2ywyh4cc5daaq0c7q2su5lqfh23sp7fkf3kt27ve5948mzpfdvckzaect2jtte308mkwlycj2u0eac077wu70vqcetkxf";
        assert!(matches!(
            decode_unified(ZMR, Network::Mainnet, zcash_ua),
            Err(WalletError::InvalidAddress(_))
        ));
    }

    /// ZEC unified addresses: the HRPs are `u` (Mainnet) / `utest` (Testnet), the
    /// receivers round-trip, a ZMR address is refused for a ZEC wallet, and the same
    /// address decodes for ZEC (the coin's own HRP) rather than for ZMR.
    #[test]
    fn zcash_unified_address_roundtrip_and_coin_checks() {
        let seed = [7u8; 64];
        let o = OrchardKeys::from_seed(ZEC, Network::Mainnet, &seed).unwrap();
        let oa = o.address(0).unwrap();
        let ua = encode_unified(ZEC, Network::Mainnet, &oa, None, None).unwrap();
        assert!(ua.starts_with("u1"), "{ua}");
        let r = decode_unified(ZEC, Network::Mainnet, &ua).unwrap().unwrap();
        assert_eq!(r.orchard, Some(oa));
        // The same string is not a Zecnero address.
        assert!(matches!(
            decode_unified(ZMR, Network::Mainnet, &ua),
            Err(WalletError::InvalidAddress(_))
        ));
        // Testnet form.
        let ut = encode_unified(ZEC, Network::Testnet, &oa, None, None).unwrap();
        assert!(ut.starts_with("utest1"), "{ut}");
        assert!(decode_unified(ZEC, Network::Testnet, &ut).unwrap().is_some());
        assert!(matches!(
            decode_unified(ZEC, Network::Mainnet, &ut),
            Err(WalletError::WrongNetwork { .. })
        ));
        // A ZMR Mainnet unified address is not a ZEC address.
        let zmr = encode_unified(ZMR, Network::Mainnet, &oa, None, None).unwrap();
        assert!(zmr.starts_with("nu1"), "{zmr}");
        assert!(matches!(
            decode_unified(ZEC, Network::Mainnet, &zmr),
            Err(WalletError::InvalidAddress(_)) | Ok(None)
        ));
    }

    /// A ZEC Revision 2 (`tu`) unified address with the Orchard receiver and a
    /// post-quantum P2SH receiver (ZIP 273, Bonsai scheme): decode keeps the receiver,
    /// stays on the R0 path (Orchard, Sapling) unchanged, and re-encodes to `tu`.
    #[test]
    fn zcash_r2_pq_p2sh_address_roundtrip() {
        use zcash_address::unified::{PqP2shReceiver, PqScheme, Uitem};
        let seed = [7u8; 64];
        let o = OrchardKeys::from_seed(ZEC, Network::Mainnet, &seed).unwrap();
        let oa = o.address(0).unwrap();
        // The commitment of the ZIP 273 worked example (no real key).
        let pq = PqP2shReceiver::from_parts(PqScheme::BONSAI, [0x11; 32]);
        let ua = unified::Address::try_from_items(
            unified::Revision::R2,
            vec![
                Uitem::Data(unified::Receiver::Orchard(oa.to_raw_address_bytes())),
                Uitem::Data(unified::Receiver::PqP2sh(pq)),
            ],
        )
        .unwrap();
        let s = ua.encode_with_hrp("tu");
        assert!(s.starts_with("tu1"), "{s}");
        let r = decode_unified(ZEC, Network::Mainnet, &s).unwrap().unwrap();
        assert_eq!(r.orchard, Some(oa));
        assert_eq!(r.sapling, None);
        assert_eq!(r.p2pkh, None);
        assert_eq!(r.p2sh, None);
        assert_eq!(r.pq_p2sh, Some(pq));
        assert_eq!(r.pq_p2sh.unwrap().scheme(), PqScheme::BONSAI);
        assert_eq!(r.pq_p2sh.unwrap().commitment(), &[0x11; 32]);
        // Not a Testnet address and not a ZMR address; ZMR has no R2 addresses.
        assert!(matches!(
            decode_unified(ZEC, Network::Testnet, &s),
            Ok(None) | Err(WalletError::WrongNetwork { .. })
        ));
        assert!(matches!(
            decode_unified(ZMR, Network::Mainnet, &s),
            Err(WalletError::InvalidAddress(_)) | Ok(None)
        ));
        // Testnet `tutest` form decodes there and not on Mainnet.
        let ut = ua.encode_with_hrp("tutest");
        assert!(ut.starts_with("tutest1"), "{ut}");
        let r = decode_unified(ZEC, Network::Testnet, &ut).unwrap().unwrap();
        assert_eq!(r.pq_p2sh, Some(pq));
        assert!(matches!(
            decode_unified(ZEC, Network::Mainnet, &ut),
            Err(WalletError::WrongNetwork { .. }) | Ok(None)
        ));
        // A transmitted `zu` address carrying the PQ receiver is refused (a `zu`
        // address must not hold a transparent receiver).
        let forged = ua.encode_with_hrp("zu");
        assert!(matches!(
            decode_unified(ZEC, Network::Mainnet, &forged),
            Err(WalletError::InvalidAddress(_))
        ));
    }

    /// ZIP 273: a post-quantum P2SH receiver is refused beside a P2PKH or Sapling
    /// receiver, and beside a P2SH receiver; the decoder's error, not a dropped field.
    #[test]
    fn r2_pq_p2sh_beside_p2pkh_or_sapling_is_refused() {
        use zcash_address::unified::{PqP2shReceiver, PqP2shReceivers, PqScheme, Uitem};
        let seed = [7u8; 64];
        let o = OrchardKeys::from_seed(ZEC, Network::Mainnet, &seed).unwrap();
        let oa = o.address(0).unwrap();
        let pq = PqP2shReceivers::from_receivers(&[PqP2shReceiver::from_parts(PqScheme::BONSAI, [0x22; 32])])
            .unwrap();
        // Encoding helper: Orchard + PQ at index 0.
        let s = encode_pq_unified(ZEC, Network::Mainnet, Some(&oa), None, &pq, 0).unwrap();
        assert!(s.starts_with("tu1"), "{s}");
        let r = decode_unified(ZEC, Network::Mainnet, &s).unwrap().unwrap();
        assert_eq!(r.pq_p2sh, Some(pq.get(0).unwrap()));
        // No receiver at or beyond the end of the list.
        assert!(matches!(
            encode_pq_unified(ZEC, Network::Mainnet, Some(&oa), None, &pq, 1),
            Err(WalletError::InvalidAddress(_))
        ));
        // Refused: for ZMR (no R2 addresses; `tu` is not a ZMR HRP).
        assert!(matches!(
            encode_pq_unified(ZMR, Network::Mainnet, Some(&oa), None, &pq, 0),
            Err(WalletError::InvalidAddress(_))
        ));
        // A tu string that holds Orchard + PQ + P2PKH does not come out of the
        // helper; build the items and check the crate refuses it on encode.
        let bad = unified::Address::try_from_items(
            unified::Revision::R2,
            vec![
                Uitem::Data(unified::Receiver::Orchard(oa.to_raw_address_bytes())),
                Uitem::Data(unified::Receiver::PqP2sh(pq.get(0).unwrap())),
                Uitem::Data(unified::Receiver::P2pkh([3; 20])),
            ],
        );
        assert!(bad.is_err(), "Orchard + PQ + P2PKH must be refused");
    }

    /// An Ironwood note (V3) survives the record round-trip: its version is
    /// stored, not assumed to be V2.
    #[test]
    fn ironwood_note_record_roundtrip() {
        let o = OrchardKeys::from_seed(ZMR, Network::Regtest, &[9u8; 64]).unwrap();
        let rho = Rho::from_bytes(&[1; 32]).unwrap();
        let rseed = (0u8..=255)
            .find_map(|b| RandomSeed::from_bytes([b; 32], &rho).into_option())
            .unwrap();
        let note = Note::from_parts(
            o.address(0).unwrap(),
            NoteValue::from_raw(54321),
            rho,
            rseed,
            NoteVersion::V3,
        )
        .unwrap();
        let nf = note.nullifier(&o.fvk).to_bytes();
        let rec = OrchardNoteRec::new("cd".into(), 2, 9, &note, false, nf, &[0u8; 512]);
        assert_eq!(rec.note_version, 3);
        let back = rec.note().unwrap();
        assert_eq!(back.version(), NoteVersion::V3);
        assert_eq!(
            orchard::note::ExtractedNoteCommitment::from(back.commitment()).to_bytes(),
            orchard::note::ExtractedNoteCommitment::from(note.commitment()).to_bytes()
        );
    }

    #[test]
    fn note_record_roundtrip() {
        let o = OrchardKeys::from_seed(ZMR, Network::Regtest, &[9u8; 64]).unwrap();
        let rho = Rho::from_bytes(&[1; 32]).unwrap();
        let rseed = (0u8..=255)
            .find_map(|b| RandomSeed::from_bytes([b; 32], &rho).into_option())
            .unwrap();
        let note = Note::from_parts(
            o.address(0).unwrap(),
            NoteValue::from_raw(12345),
            rho,
            rseed,
            NoteVersion::V2,
        )
        .unwrap();
        let nf = note.nullifier(&o.fvk).to_bytes();
        let rec = OrchardNoteRec::new("ab".into(), 1, 7, &note, false, nf, &[0u8; 512]);
        let back = rec.note().unwrap();
        assert_eq!(
            orchard::note::ExtractedNoteCommitment::from(back.commitment()).to_bytes(),
            orchard::note::ExtractedNoteCommitment::from(note.commitment()).to_bytes()
        );
        assert_eq!(back.nullifier(&o.fvk).to_bytes(), nf);
        let mut tree = OrchardTree::empty();
        tree.append(MerkleHashOrchard::from_cmx(&note.commitment().into()))
            .unwrap();
        let t2 = tree_from_hex(&tree_hex(&tree)).unwrap();
        assert_eq!(t2.root(), tree.root());
        assert_eq!(tree_from_hex("000000").unwrap().size(), 0);
    }

    /// `z_gettreestate 3428144` on a Zcash Mainnet node (Zebra, the node implementation
    /// for Zcash — not Zecnero's zecnerod), just past NU6.3 (Ironwood activation
    /// 3,428,143): the Ironwood frontier parses with the Orchard frontier encoding and
    /// its root is `finalRoot` as printed, bytes not reversed — the same convention as
    /// Orchard (`root_rpc_hex`). This pins down the *encoding* of the Zcash node's
    /// Ironwood section; it says nothing about zecnerod.
    #[test]
    fn zcash_node_ironwood_tree_state_vector() {
        let state = "016c92564c58eb9e7c3bed41bc4b06aa5c870c721355eb3cf89edd5c4f1e789d3a01176e50816d91436081db8617c5e05a13e13dbf858faa63d4daf8b8fbdb11a20c1f00000000000000000000000000000000000000000000000000000000000000";
        let t = ironwood_tree_from_hex(state).unwrap();
        assert_eq!(t.size(), 2);
        assert_eq!(
            root_rpc_hex(&t),
            "1fc133493a7c6d369ece9b5f50eec778ee72eb5488b0b10803b915d6f72d920b"
        );
        assert_eq!(ironwood_tree_hex(&t), state);
    }

    /// `z_gettreestate 110` on a Regtest zecnerod (ws-a NU1) after ten Orchard commitments:
    /// the frontier parses and its root is `finalRoot` as printed, bytes not reversed.
    #[test]
    fn node_tree_state_vector() {
        let state = "0130c520be91f5401e99ff3a0b33d7572d366169f8fc1c0cabfb1538581152d01c01c028aa24185e7de1f7c34eb35ef91beb7a3620004135e51810c0f7f233d7e6201f0000012b14a50f521b3a2757d9537f2833c586fec0adfc5503e2192cb1135eb994333200000000000000000000000000000000000000000000000000000000";
        let t = tree_from_hex(state).unwrap();
        assert_eq!(t.size(), 10);
        assert_eq!(
            root_rpc_hex(&t),
            "b8d265c33bd4a46b35306b6ac5f47091f16e168d988f5a5b8a56e3be2b0d9506"
        );
        assert_eq!(tree_hex(&t), state);
    }
}

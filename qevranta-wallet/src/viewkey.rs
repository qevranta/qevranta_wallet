//! Viewing keys: export (ZIP-316 unified full and incoming viewing keys, the ZIP-32 Sapling
//! extended full viewing key) and import, for watch-only wallets (API v4.2). Both coins are
//! covered: the tables below are Zecnero's; Zcash's keys use the `u`/`uview`/`zxviews`
//! family, which `import_viewing_key_for` checks separately (`viewkey.rs`, ZEC branch).
//!
//! Encodings, all with Zecnero's prefixes from the vendored zcash_protocol constants:
//!
//! | key | Mainnet | Testnet | Regtest |
//! |---|---|---|---|
//! | unified full viewing key (UFVK, ZIP-316) | `nuview1...` | `nuviewtest1...` | `nuviewregtest1...` |
//! | unified incoming viewing key (UIVK, ZIP-316) | `nuivk1...` | `nuivktest1...` | `nuivkregtest1...` |
//! | Sapling extended full viewing key (ZIP-32) | `nxviews1...` | `nxviewtestsapling1...` | `nxviewregtestsapling1...` |
//! | Sapling incoming viewing key (spec "Sapling Encodings") | `nivks1...` | `nivktestsapling1...` | `nivkregtestsapling1...` |
//!
//! The HRPs are those of the vendored zcash_protocol constants, except the Sapling incoming
//! viewing key's, which zcash_protocol does not carry: Mainnet and Testnet from the spec's
//! table ("Sapling Encodings", `sec:addressencodings`), Regtest by the same pattern as the
//! other Regtest prefixes. A bare Sapling `ivk` (32 bytes) has no diversifier key, so it can
//! decrypt deposits but can neither make addresses nor say which diversified address was paid:
//! it is exported for other tools, and a watch-only wallet imports the unified incoming viewing
//! key instead (also offered with only its Sapling item: diversifier key and `ivk`, ZIP-316).
//!
//! The keys are those of account 0 (`m_Sapling/32'/coin_type'/0'`, `m_Orchard/32'/coin_type'/0'`;
//! coin type 8733 on Mainnet, 1 on Testnet and Regtest). The transparent (mining) key is not
//! part of any export: transparent addresses only receive coinbase on Zecnero, and an exchange
//! never takes transparent deposits.
//!
//! ZEC Revision 2 post-quantum P2SH (ZIP 273, NU8): a Revision 2 UIVK carries the
//! `PqP2shReceivers` list (typecode 0x04, Bonsai scheme) beside Orchard, under the R2 HRPs
//! (`uvi1...` Mainnet, `uvitest1...` Testnet). A plain ZEC wallet has no PQ list (no derivation path
//! for Bonsai keys exists), so its UIVK stays Revision 0; `encode_uivk` switches to R2 when a
//! list is present. A UIVK with a PQ list has no `Sapling` item (ZIP 273 forbids it). A UFVK
//! cannot carry the list: the codec defines no PQ item for a full viewing key, so `encode_ufvk`
//! stays R0 and a full key does not include the PQ receivers.
//! Revision 2 UIVKs are decoded for ZEC only (ZMR has no R2 addresses or keys); an R2 UIVK with
//! no PQ list is accepted as a plain R2 UIVK (`decode`); a PQ item in an R0 UIVK is refused.
//!
//! Mainnet is Orchard only (API v4.3): its keys carry only the Orchard item, it has no Sapling
//! forms, and an imported Mainnet key is used for its Orchard item alone.
//!
//! What each key reveals:
//! - **Full viewing key** (UFVK or Sapling extfvk): every incoming payment (amount, memo,
//!   receiving address) and every outgoing payment (recipient, amount, memo) of the account,
//!   and which notes are spent, so the exact balance. Not the power to spend.
//! - **Incoming viewing key** (UIVK): incoming payments to the account's external addresses
//!   (amount, memo, receiving address) only. Not spends, change, outgoing payments or the
//!   balance after spends. Not the power to spend.

use std::fmt;

use orchard::keys::{
    FullViewingKey as OrchardFvk, IncomingViewingKey as OrchardIvk,
    OutgoingViewingKey as OrchardOvk, Scope as OScope,
};
use sapling::keys::{NullifierDerivingKey, OutgoingViewingKey, PreparedIncomingViewingKey};
use sapling::zip32::{
    DiversifiableFullViewingKey, ExtendedFullViewingKey, IncomingViewingKey as SaplingIvk,
};
use sapling::PaymentAddress;
use serde::{Deserialize, Serialize};
use zcash_address::unified::{self, Container, Encoding};
use zcash_protocol::consensus::{NetworkConstants, NetworkType};
use zip32::Scope;

use crate::error::{Result, WalletError};
use crate::params::{CoinPolicy, Network, ZcashCoin, ZcashParams};

// Debug never prints key material: a logged viewing key reveals the account's history.
impl fmt::Debug for SaplingView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SaplingView::Full(_) => f.write_str("SaplingView::Full(<redacted>)"),
            SaplingView::Incoming(_) => f.write_str("SaplingView::Incoming(<redacted>)"),
        }
    }
}

impl fmt::Debug for OrchardView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OrchardView::Full(_) => f.write_str("OrchardView::Full(<redacted>)"),
            OrchardView::Incoming(_) => f.write_str("OrchardView::Incoming(<redacted>)"),
        }
    }
}

impl fmt::Debug for ViewingKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ViewingKeys")
            .field("sapling", &self.sapling.as_ref().map(|_| "<redacted>"))
            .field("orchard", &self.orchard.as_ref().map(|_| "<redacted>"))
            .field(
                "pq_receivers",
                &self.pq_receivers.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl fmt::Debug for ViewingKeyExport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ViewingKeyExport")
            .field("network", &self.network)
            .field("keys", &"<redacted>")
            .finish()
    }
}

impl fmt::Debug for DecodedKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecodedKey")
            .field("keys", &"<redacted>")
            .field("encoding", &self.encoding)
            .finish()
    }
}

/// A wallet's Sapling viewing capability.
// One per wallet: the size difference between the variants does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Clone)]
pub enum SaplingView {
    /// Full viewing key: both scopes, nullifiers, outgoing recovery.
    Full(DiversifiableFullViewingKey),
    /// Incoming viewing key: external scope only, no nullifiers.
    Incoming(SaplingIvk),
}

/// A wallet's Orchard viewing capability.
#[derive(Clone)]
pub enum OrchardView {
    Full(OrchardFvk),
    Incoming(OrchardIvk),
}

/// Viewing keys of one account: what a scan, the address book and the history need. A
/// seeded wallet has full keys for both pools; a watch-only wallet has what was imported.
#[derive(Clone)]
pub struct ViewingKeys {
    pub sapling: Option<SaplingView>,
    pub orchard: Option<OrchardView>,
    /// ZEC Revision 2 post-quantum P2SH receivers (ZIP 273) as a UIVK carries them; only a
    /// watch-only wallet imported from an R2 UIVK has them. No derivation path for Bonsai
    /// keys is defined, so a seeded wallet has `None` here.
    pub pq_receivers: Option<unified::PqP2shReceivers>,
}

/// What a watch-only wallet can see (API v4.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewScope {
    /// A full viewing key: incoming, outgoing, spends and the exact balance.
    Full,
    /// An incoming viewing key: incoming payments to external addresses only.
    Incoming,
}

/// The encodings of one account's viewing keys, as `export` returns them (API v4.2).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewingKeyExport {
    pub network: Network,
    /// ZIP-316 unified full viewing key: Sapling and Orchard items (`nuview1...`). `None` for a
    /// watch-only wallet imported from an incoming viewing key.
    pub ufvk: Option<String>,
    /// ZIP-316 unified incoming viewing key: Sapling and Orchard items (`nuivk1...`). ZEC with
    /// a PQ receiver list: a Revision 2 key (`uvi1...`) whose list has one entry, at index 0, and
    /// no index-mapping item. The omitted mapping means index 0 maps to that entry, so the holder
    /// may issue the index-0 PQ receiver (address issuance, not spending). No monitoring-only R2
    /// export exists: the codec cannot encode the explicit empty mapping (0xE2).
    pub uivk: String,
    /// ZIP-32 Sapling extended full viewing key (`nxviews1...`), the zcashd
    /// `z_exportviewingkey` format. Only from a seeded wallet (it carries the chain code), or
    /// from a watch-only wallet imported from one.
    pub sapling_extfvk: Option<String>,
    /// The Sapling incoming viewing key as a UIVK with only its Sapling item (`nuivk1...`): the
    /// Sapling-only key a watch-only wallet can import.
    pub sapling_uivk: Option<String>,
    /// The bare Sapling incoming viewing key in the spec's encoding (`nivks1...`). It cannot make
    /// addresses or attribute deposits to them, so watch-only wallets do not import it.
    pub sapling_ivk: Option<String>,
}

/// HRP of a bare Sapling incoming viewing key (spec "Sapling Encodings"):
/// `nivks` / `nivktestsapling` (Zecnero) or `zivks` / `zivktestsapling` (Zcash).
/// Zcash has no regtest network in this project; ZEC + Regtest is refused earlier
/// (`ZcashParams::ensure_supported`).
pub fn sapling_ivk_hrp(coin: ZcashCoin, network: Network) -> &'static str {
    match (coin, network) {
        (ZcashCoin::Zecnero, Network::Mainnet) => "nivks",
        (ZcashCoin::Zecnero, Network::Testnet) => "nivktestsapling",
        (ZcashCoin::Zecnero, Network::Regtest) => "nivkregtestsapling",
        (ZcashCoin::Zcash, Network::Mainnet) => "zivks",
        (ZcashCoin::Zcash, Network::Testnet) => "zivktestsapling",
        (ZcashCoin::Zcash, Network::Regtest) => "zivkregtestsapling",
    }
}

/// HRP of a bare (non-extended) Sapling full viewing key (spec "Sapling Encodings"):
/// `nviews` / `nviewtestsapling` (Zecnero) or `zviews` / `zviewtestsapling` (Zcash).
fn sapling_fvk_hrp(coin: ZcashCoin, network: Network) -> &'static str {
    match (coin, network) {
        (ZcashCoin::Zecnero, Network::Mainnet) => "nviews",
        (ZcashCoin::Zecnero, Network::Testnet) => "nviewtestsapling",
        (ZcashCoin::Zecnero, Network::Regtest) => "nviewregtestsapling",
        (ZcashCoin::Zcash, Network::Mainnet) => "zviews",
        (ZcashCoin::Zcash, Network::Testnet) => "zviewtestsapling",
        (ZcashCoin::Zcash, Network::Regtest) => "zviewregtestsapling",
    }
}

/// HRP of a Revision 2 ZEC unified incoming viewing key (`uvi` Mainnet, `uvitest` Testnet,
/// `uviregtest` Regtest), the only UIVK form that can carry a post-quantum P2SH
/// receiver list. `None` for Zecnero: it has no Revision 2 key encodings.
fn r2_uivk_hrp(coin: ZcashCoin, network: Network) -> Option<&'static str> {
    if coin != ZcashCoin::Zcash {
        return None;
    }
    Some(match network {
        Network::Mainnet => zcash_address::constants::mainnet::HRP_UNIFIED_IVK_R2,
        Network::Testnet => zcash_address::constants::testnet::HRP_UNIFIED_IVK_R2,
        Network::Regtest => zcash_address::constants::regtest::HRP_UNIFIED_IVK_R2,
    })
}

fn coin_name(coin: ZcashCoin) -> &'static str {
    match coin {
        ZcashCoin::Zecnero => "Zecnero",
        ZcashCoin::Zcash => "Zcash",
    }
}

fn bad(m: impl Into<String>) -> WalletError {
    WalletError::InvalidKey(m.into())
}

impl ViewingKeys {
    /// The post-quantum P2SH receiver list of a seed-backed ZEC wallet, under the ZIP 333
    /// "Initial restrictions": the external scope, key index 0, Bonsai regular mode, one
    /// receiver. Zecnero returns `None` (no post-quantum support).
    ///
    /// The receiver is derived from the seed with `zcash_keys`' ZIP 333 implementation;
    /// the wallet never derives a PQ key from an imported receiver.
    pub fn seed_pq_receivers(
        coin: ZcashCoin,
        network: Network,
        seed: &[u8],
    ) -> Result<Option<unified::PqP2shReceivers>> {
        if coin != ZcashCoin::Zcash {
            return Ok(None);
        }
        let (_, public_key) = Self::seed_pq_signer(network, seed)?;
        let receiver = zcash_keys::keys::transparent::pq::pq_receiver(&public_key);
        Ok(unified::PqP2shReceivers::from_receivers(&[receiver]))
    }

    /// The same ZIP 333 origin is used for receive, restore, and spend.
    pub(crate) fn seed_pq_signer(
        network: Network,
        seed: &[u8],
    ) -> Result<(
        zcash_keys::keys::transparent::pq::SeedPqSigner,
        zcash_transparent::bundle::pq::bonsai::PublicKey,
    )> {
        use zcash_keys::keys::transparent::pq::{PqKeyOrigin, SeedPqSigner};
        use zcash_transparent::bundle::pq::{bonsai::KeyMode, PqKeyIndex, Scheme};
        let index = PqKeyIndex::from_u32(0)
            .ok_or_else(|| WalletError::Internal("PQ key index 0".into()))?;
        let origin = PqKeyOrigin::zip333(
            match network {
                Network::Mainnet => NetworkType::Main,
                Network::Testnet => NetworkType::Test,
                Network::Regtest => NetworkType::Regtest,
            },
            zip32::AccountId::ZERO,
            Scope::External,
            index,
            Scheme::BONSAI,
            KeyMode::Regular,
        );
        let mut signer = SeedPqSigner::new(secrecy::SecretVec::new(seed.to_vec()))
            .map_err(|e| WalletError::Internal(format!("PQ signer: {e}")))?;
        let public_key = signer
            .public_key(&origin)
            .map_err(|e| WalletError::Internal(format!("PQ key: {e}")))?;
        signer.register(origin, public_key);
        Ok((signer, public_key))
    }

    /// Full keys of a seeded wallet, with the seed's PQ receiver list.
    pub fn full_with_pq(
        dfvk: DiversifiableFullViewingKey,
        ofvk: OrchardFvk,
        pq_receivers: Option<unified::PqP2shReceivers>,
    ) -> ViewingKeys {
        ViewingKeys {
            sapling: Some(SaplingView::Full(dfvk)),
            orchard: Some(OrchardView::Full(ofvk)),
            pq_receivers,
        }
    }

    /// The full Orchard key alone (no Sapling), with the seed's PQ receiver list.
    pub fn orchard_only_with_pq(
        ofvk: OrchardFvk,
        pq_receivers: Option<unified::PqP2shReceivers>,
    ) -> ViewingKeys {
        ViewingKeys {
            sapling: None,
            orchard: Some(OrchardView::Full(ofvk)),
            pq_receivers,
        }
    }

    /// Full keys of a seeded wallet.
    pub fn full(dfvk: DiversifiableFullViewingKey, ofvk: OrchardFvk) -> ViewingKeys {
        ViewingKeys {
            sapling: Some(SaplingView::Full(dfvk)),
            orchard: Some(OrchardView::Full(ofvk)),
            pq_receivers: None,
        }
    }

    /// The full Orchard key alone: a seeded wallet on a network without Sapling (Mainnet).
    pub fn orchard_only(ofvk: OrchardFvk) -> ViewingKeys {
        ViewingKeys {
            sapling: None,
            orchard: Some(OrchardView::Full(ofvk)),
            pq_receivers: None,
        }
    }

    /// Watch-only keys from a ZEC Revision 2 UIVK: Orchard (and optionally Sapling) plus the
    /// post-quantum P2SH receiver list. The list is kept as imported; it is not a spendable
    /// receiver for this wallet yet.
    pub fn from_r2_uivk(
        orchard: Option<OrchardIvk>,
        sapling: Option<SaplingIvk>,
        pq_receivers: Option<unified::PqP2shReceivers>,
    ) -> ViewingKeys {
        ViewingKeys {
            sapling: sapling.map(SaplingView::Incoming),
            orchard: orchard.map(OrchardView::Incoming),
            pq_receivers,
        }
    }

    /// Full or incoming. A key that is full in one pool and incoming in the other does not
    /// exist in either encoding, so one answer covers both pools.
    pub fn scope(&self) -> ViewScope {
        let full = matches!(self.sapling, Some(SaplingView::Full(_)) | None)
            && matches!(self.orchard, Some(OrchardView::Full(_)) | None);
        if full {
            ViewScope::Full
        } else {
            ViewScope::Incoming
        }
    }

    /// The Sapling full viewing key, if this is one.
    pub fn sapling_dfvk(&self) -> Option<&DiversifiableFullViewingKey> {
        match &self.sapling {
            Some(SaplingView::Full(d)) => Some(d),
            _ => None,
        }
    }

    /// The Orchard full viewing key, if this is one.
    pub fn orchard_fvk(&self) -> Option<&OrchardFvk> {
        match &self.orchard {
            Some(OrchardView::Full(f)) => Some(f),
            _ => None,
        }
    }

    /// Prepared Sapling IVKs to trial-decrypt with: external and internal for a full key,
    /// external only for an incoming key.
    pub fn sapling_ivks(&self) -> Vec<(Scope, PreparedIncomingViewingKey)> {
        match &self.sapling {
            Some(SaplingView::Full(d)) => vec![
                (
                    Scope::External,
                    PreparedIncomingViewingKey::new(&d.to_ivk(Scope::External)),
                ),
                (
                    Scope::Internal,
                    PreparedIncomingViewingKey::new(&d.to_ivk(Scope::Internal)),
                ),
            ],
            Some(SaplingView::Incoming(i)) => vec![(Scope::External, i.prepare())],
            None => vec![],
        }
    }

    /// Sapling nullifier deriving key of `scope` (full keys only).
    pub fn sapling_nk(&self, scope: Scope) -> Option<NullifierDerivingKey> {
        self.sapling_dfvk().map(|d| d.to_nk(scope))
    }

    /// Sapling outgoing viewing key of `scope` (full keys only).
    pub fn sapling_ovk(&self, scope: Scope) -> Option<OutgoingViewingKey> {
        self.sapling_dfvk().map(|d| d.to_ovk(scope))
    }

    /// Orchard IVKs to trial-decrypt with, with their scopes.
    pub fn orchard_ivks(&self) -> Vec<(OScope, OrchardIvk)> {
        match &self.orchard {
            Some(OrchardView::Full(f)) => vec![
                (OScope::External, f.to_ivk(OScope::External)),
                (OScope::Internal, f.to_ivk(OScope::Internal)),
            ],
            Some(OrchardView::Incoming(i)) => vec![(OScope::External, i.clone())],
            None => vec![],
        }
    }

    /// Orchard outgoing viewing keys (full keys only).
    pub fn orchard_ovks(&self) -> Vec<OrchardOvk> {
        self.orchard_fvk()
            .map(|f| vec![f.to_ovk(OScope::External), f.to_ovk(OScope::Internal)])
            .unwrap_or_default()
    }

    /// The external Sapling address at the first valid diversifier index >= `j`.
    pub fn sapling_address_from(&self, j: u128) -> Result<(u128, PaymentAddress)> {
        let idx = zip32::DiversifierIndex::try_from(j)
            .map_err(|_| WalletError::Internal("diversifier index".into()))?;
        let found = match &self.sapling {
            Some(SaplingView::Full(d)) => d.find_address(idx),
            Some(SaplingView::Incoming(i)) => i.find_address(idx),
            None => {
                return Err(WalletError::WatchOnly(
                    "this watch-only wallet has no Sapling key".into(),
                ))
            }
        };
        let (i, a) = found.ok_or_else(|| WalletError::Internal("no diversifier found".into()))?;
        Ok((u128::from(i), a))
    }

    /// The external Orchard address at diversifier index `j` (every index is valid).
    pub fn orchard_address(&self, j: u128) -> Option<orchard::Address> {
        let idx = zip32::DiversifierIndex::try_from(j).ok()?;
        match &self.orchard {
            Some(OrchardView::Full(f)) => Some(f.address_at(idx, OScope::External)),
            Some(OrchardView::Incoming(i)) => Some(i.address_at(idx)),
            None => None,
        }
    }

    /// Diversifier index and scope of one of this account's Sapling addresses.
    pub fn sapling_index_of(&self, a: &PaymentAddress) -> Option<(u128, Scope)> {
        match &self.sapling {
            Some(SaplingView::Full(d)) => d.decrypt_diversifier(a).map(|(j, s)| (u128::from(j), s)),
            Some(SaplingView::Incoming(i)) => i
                .decrypt_diversifier(a)
                .map(|j| (u128::from(j), Scope::External)),
            None => None,
        }
    }

    /// Diversifier index and scope of one of this account's Orchard addresses.
    pub fn orchard_index_of(&self, a: &orchard::Address) -> Option<(u128, OScope)> {
        for (scope, ivk) in self.orchard_ivks() {
            if let Some(j) = ivk.diversifier_index(a) {
                return Some((u128::from(j), scope));
            }
        }
        None
    }

    /// The Sapling change (internal) address, full keys only.
    pub fn sapling_change_address(&self) -> Option<PaymentAddress> {
        self.sapling_dfvk().map(|d| d.change_address().1)
    }

    /// The Orchard change (internal) address, full keys only.
    pub fn orchard_change_address(&self) -> Option<orchard::Address> {
        self.orchard_fvk()
            .map(|f| f.address_at(0u32, OScope::Internal))
    }

    /// ZIP-316 unified full viewing key, if both parts are full keys.
    pub fn encode_ufvk(&self, coin: ZcashCoin, network: Network) -> Option<String> {
        if self.scope() != ViewScope::Full {
            return None;
        }
        let mut items = vec![];
        if let Some(f) = self.orchard_fvk() {
            items.push(unified::Uitem::Data(unified::Fvk::Orchard(f.to_bytes())));
        }
        if let Some(d) = self.sapling_dfvk() {
            items.push(unified::Uitem::Data(unified::Fvk::Sapling(d.to_bytes())));
        }
        unified::Ufvk::try_from_items(unified::Revision::R0, items)
            .ok()
            .map(|u| u.encode_with_hrp(ZcashParams::new(coin, network).hrp_unified_fvk()))
    }

    fn sapling_ivk(&self) -> Option<SaplingIvk> {
        match &self.sapling {
            Some(SaplingView::Full(d)) => Some(d.to_external_ivk()),
            Some(SaplingView::Incoming(i)) => Some(i.clone()),
            None => None,
        }
    }

    fn orchard_ivk(&self) -> Option<OrchardIvk> {
        match &self.orchard {
            Some(OrchardView::Full(f)) => Some(f.to_ivk(OScope::External)),
            Some(OrchardView::Incoming(i)) => Some(i.clone()),
            None => None,
        }
    }

    /// ZIP-316 unified incoming viewing key (external scope).
    ///
    /// ZEC with a PQ receiver list encodes Revision 2 (`uvi...`, `uvitest...`) with the Orchard
    /// and `PqP2sh` items; everything else stays Revision 0. A PQ list beside a Sapling item is
    /// refused by the codec (ZIP 273), so that combination never encodes.
    ///
    /// The R2 UIVK carries no index-mapping item (0xE2). Vendor zcash_address 0.15.1 refuses
    /// that typecode on encode and decode, so the omitted mapping is the only encoding: index 0
    /// maps to the single entry, so the holder may issue that receiver (address issuance, not
    /// spending). No monitoring-only R2 export exists until the codec can encode the empty mapping.
    pub fn encode_uivk(&self, coin: ZcashCoin, network: Network) -> Result<String> {
        let mut items = vec![];
        if let Some(i) = self.orchard_ivk() {
            items.push(unified::Uitem::Data(unified::Ivk::Orchard(i.to_bytes())));
        }
        if let Some(i) = self.sapling_ivk() {
            items.push(unified::Uitem::Data(unified::Ivk::Sapling(i.to_bytes())));
        }
        if let Some(pq) = &self.pq_receivers {
            if coin != ZcashCoin::Zcash {
                return Err(WalletError::InvalidAddress(
                    "post-quantum receivers are ZEC Revision 2 keys only".into(),
                ));
            }
            items.push(unified::Uitem::Data(unified::Ivk::PqP2sh(pq.clone())));
            let u = unified::Uivk::try_from_items(unified::Revision::R2, items)
                .map_err(|e| WalletError::Internal(format!("unified IVK: {e}")))?;
            return Ok(u.encode_with_hrp(r2_uivk_hrp(coin, network).ok_or_else(|| {
                WalletError::InvalidAddress(
                    "post-quantum receivers are ZEC Revision 2 keys only".into(),
                )
            })?));
        }
        let u = unified::Uivk::try_from_items(unified::Revision::R0, items)
            .map_err(|e| WalletError::Internal(format!("unified IVK: {e}")))?;
        Ok(u.encode_with_hrp(ZcashParams::new(coin, network).hrp_unified_ivk()))
    }

    /// The Sapling incoming viewing key as a UIVK with only a Sapling item.
    pub fn encode_sapling_uivk(&self, coin: ZcashCoin, network: Network) -> Option<String> {
        let i = self.sapling_ivk()?;
        unified::Uivk::try_from_items(
            unified::Revision::R0,
            vec![unified::Uitem::Data(unified::Ivk::Sapling(i.to_bytes()))],
        )
        .ok()
        .map(|u| u.encode_with_hrp(ZcashParams::new(coin, network).hrp_unified_ivk()))
    }

    /// The bare Sapling incoming viewing key, `nivks1...` (32 bytes, Bech32).
    pub fn encode_sapling_ivk(&self, coin: ZcashCoin, network: Network) -> Option<String> {
        let i = self.sapling_ivk()?;
        let hrp = bech32::Hrp::parse(sapling_ivk_hrp(coin, network)).expect("valid HRP");
        bech32::encode::<bech32::Bech32>(hrp, &i.to_bytes()[32..]).ok()
    }

    /// The same keys reduced to incoming viewing keys (what a deposit watcher needs).
    pub fn to_incoming(&self) -> ViewingKeys {
        ViewingKeys {
            sapling: self.sapling_ivk().map(SaplingView::Incoming),
            orchard: self.orchard_ivk().map(OrchardView::Incoming),
            pq_receivers: self.pq_receivers.clone(),
        }
    }
}

/// Encodes a ZIP-32 Sapling extended full viewing key with the network's HRP (Bech32, as
/// zcashd's `z_exportviewingkey`).
pub fn encode_sapling_extfvk(
    coin: ZcashCoin,
    network: Network,
    xfvk: &ExtendedFullViewingKey,
) -> String {
    let mut v = vec![];
    xfvk.write(&mut v).expect("writing to a Vec cannot fail");
    let hrp =
        bech32::Hrp::parse(ZcashParams::new(coin, network).hrp_sapling_extended_full_viewing_key())
            .expect("valid HRP");
    bech32::encode::<bech32::Bech32>(hrp, &v).expect("length within Bech32 limits")
}

/// What `decode` found.
#[derive(Clone)]
pub struct DecodedKey {
    pub keys: ViewingKeys,
    /// "ufvk", "uivk" or "sapling-extfvk".
    pub encoding: &'static str,
}

/// Parses a viewing key of `coin` on `network`: a unified full or incoming viewing key, or a
/// Sapling extended full viewing key. Refuses the other coin's keys, other networks' keys,
/// spending keys and keys with no shielded item this wallet can scan.
pub fn decode(coin: ZcashCoin, network: Network, s: &str) -> Result<DecodedKey> {
    let s = s.trim();
    let lower = s.to_ascii_lowercase();
    // A spending key starts with its HRP. Matching the prefix only keeps a viewing key
    // that merely contains the word from being refused.
    if lower.starts_with("secret") {
        return Err(bad("this is a spending key, not a viewing key; a watch-only wallet never holds a spending key"));
    }
    // The other coin's viewing-key prefixes. For Zecnero a Zcash uview/uivk/zxview key is a
    // wrong-coin key (the ZMR HRPs are nuview/nuivk/nxview); for Zcash, Zecnero's
    // nuview/nuivk/nxview are the wrong-coin ones and the uview/uivk/zxview prefixes are
    // the coin's own (handled below through `decode_with_hrp`).
    match coin {
        ZcashCoin::Zecnero => {
            for (p, what) in [
                ("uview", "unified full viewing key"),
                ("uivk", "unified incoming viewing key"),
                ("zxview", "Sapling viewing key"),
            ] {
                if lower.starts_with(p) {
                    return Err(bad(format!(
                        "this is a Zcash {what}; Zecnero viewing keys start with nuview, nuivk or nxview (see `viewing-key`)"
                    )));
                }
            }
        }
        ZcashCoin::Zcash => {
            for (p, what) in [
                ("nuview", "unified full viewing key"),
                ("nuivk", "unified incoming viewing key"),
                ("nxview", "Sapling viewing key"),
            ] {
                if lower.starts_with(p) {
                    return Err(bad(format!(
                        "this is a Zecnero {what}; Zcash viewing keys start with uview, uivk or zxviews (see `viewing-key`)"
                    )));
                }
            }
        }
    }
    let found_name = |n: NetworkType| match n {
        NetworkType::Main => "Mainnet",
        NetworkType::Test => "Testnet",
        NetworkType::Regtest => "Regtest",
    };
    // ZMR's UFVK HRP (nuview / nuviewtest / nuviewregtest) is not in
    // zcash_address's table; decode under the wallet's own HRP. A Zcash uview...
    // already failed the prefix refusal above, so a failure here means the
    // string is not a UFVK of this network at all: fall through.
    if let Ok((_revision, ufvk)) = unified::Ufvk::decode_with_hrp(
        ZcashParams::new(coin, network).hrp_unified_fvk(),
        s,
    ) {
        // The HRP is this network's own (checked by decode_with_hrp), so the
        // network match needs no second test here; checked() re-verifies.
        let mut k = ViewingKeys {
            sapling: None,
            orchard: None,
            pq_receivers: None,
        };
        for item in ufvk.items() {
            match item {
                unified::Fvk::Sapling(b) => {
                    k.sapling = Some(SaplingView::Full(
                        DiversifiableFullViewingKey::from_bytes(&b)
                            .ok_or_else(|| bad("invalid Sapling item"))?,
                    ))
                }
                unified::Fvk::Orchard(b) => {
                    k.orchard = Some(OrchardView::Full(
                        OrchardFvk::from_bytes(&b).ok_or_else(|| bad("invalid Orchard item"))?,
                    ))
                }
                // Transparent (mining) and unknown items are not scanned.
                _ => {}
            }
        }
        return checked(coin, network, k, "ufvk");
    }
    // ZIP 316 UIVK: Revision 0 under the coin's R0 HRP (`uivk...`), or ZEC Revision 2
    // under the R2 HRP (`uvi...`, which can carry a post-quantum P2SH receiver list).
    let uivk_hrps: Vec<&'static str> = std::iter::once(ZcashParams::new(coin, network).hrp_unified_ivk())
        .chain(r2_uivk_hrp(coin, network))
        .collect();
    for hrp in uivk_hrps {
        let Ok((revision, uivk)) = unified::Uivk::decode_with_hrp(hrp, s) else {
            continue;
        };
        let mut k = ViewingKeys {
            sapling: None,
            orchard: None,
            pq_receivers: None,
        };
        for item in uivk.items() {
            match item {
                unified::Ivk::Sapling(b) => {
                    k.sapling = Some(SaplingView::Incoming(
                        Option::from(SaplingIvk::from_bytes(&b))
                            .ok_or_else(|| bad("invalid Sapling item"))?,
                    ))
                }
                unified::Ivk::Orchard(b) => {
                    k.orchard = Some(OrchardView::Incoming(
                        Option::from(OrchardIvk::from_bytes(&b))
                            .ok_or_else(|| bad("invalid Orchard item"))?,
                    ))
                }
                // ZIP 273: the post-quantum P2SH receiver list is permitted only in a
                // Revision 2 UIVK. The Revision 0 / 2 HRPs differ, so this arm only sees
                // one in R2; a Revision 0 container carrying the raw typecode arrives as
                // `Ivk::Unknown` and is refused by the check below.
                unified::Ivk::PqP2sh(receivers) => {
                    if revision != unified::Revision::R2 {
                        return Err(bad(
                            "a post-quantum P2SH receiver list is only permitted in a Revision 2 unified incoming viewing key (uvi...)",
                        ));
                    }
                    k.pq_receivers = Some(receivers);
                }
                unified::Ivk::Unknown { typecode, .. } => {
                    if typecode == u32::from(zcash_address::unified::DataTypecode::PqP2sh) {
                        return Err(bad(
                            "a post-quantum P2SH receiver item is only permitted in a Revision 2 unified incoming viewing key (uvi...)",
                        ));
                    }
                }
                _ => {}
            }
        }
        return checked(coin, network, k, "uivk");
    }
    // Another network's key of this coin: no HRP of this network decoded it, but the HRP
    // is one of the coin's. Name the network it belongs to, longest HRP first
    // (nuviewregtest before nuview before nu; uviewregtest before uview before u...).
    for other in [Network::Regtest, Network::Testnet, Network::Mainnet] {
        if other == network {
            continue;
        }
        let p = ZcashParams::new(coin, other);
        if lower.starts_with(p.hrp_unified_fvk()) || lower.starts_with(p.hrp_unified_ivk()) {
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
    // A Zecnero-keyed UFVK/UIVK left over for a ZEC wallet is a wrong-coin key (the
    // Zecnero HRPs are not in zcash_address's table, so `unified::Ufvk::decode` cannot
    // see it; the prefix refusal above already named it). For a ZMR wallet the fallback
    // below still reports a Zcash key of another network as WrongNetwork.
    if coin == ZcashCoin::Zecnero {
        if let Ok((net, _revision, _ufvk)) = unified::Ufvk::decode(s) {
            return Err(WalletError::WrongNetwork {
                expected: network,
                found: found_name(net).into(),
            });
        }
        if let Ok((net, _revision, _uivk)) = unified::Uivk::decode(s) {
            return Err(WalletError::WrongNetwork {
                expected: network,
                found: found_name(net).into(),
            });
        }
    }
    if let Ok(parsed) = bech32::primitives::decode::CheckedHrpstring::new::<bech32::Bech32>(s) {
        let hrp = parsed.hrp().to_string();
        for n in [Network::Mainnet, Network::Testnet, Network::Regtest] {
            if hrp == sapling_ivk_hrp(coin, n) || hrp == sapling_fvk_hrp(coin, n) {
                let is_ivk = hrp.starts_with("nivk") || hrp.starts_with("zivk");
                return Err(bad(format!(
                    "a bare Sapling {} key ({hrp}...) has no diversifier key, so a watch-only wallet could neither make \
                     deposit addresses nor attribute deposits to them; import the unified {} viewing key \
                     (`viewing-key{}` on the wallet that holds the seed) instead",
                    if is_ivk { "incoming viewing" } else { "full viewing" },
                    if is_ivk { "incoming" } else { "full" },
                    if is_ivk { " --incoming" } else { "" },
                )));
            }
            if hrp == ZcashParams::new(coin, n).hrp_sapling_extended_full_viewing_key() {
                if n != network {
                    return Err(WalletError::WrongNetwork {
                        expected: network,
                        found: n.to_string(),
                    });
                }
                let bytes: Vec<u8> = parsed.byte_iter().collect();
                let x = ExtendedFullViewingKey::read(&bytes[..])
                    .map_err(|_| bad("invalid Sapling extended full viewing key"))?;
                let k = ViewingKeys {
                    sapling: Some(SaplingView::Full(x.to_diversifiable_full_viewing_key())),
                    orchard: None,
                    pq_receivers: None,
                };
                return checked(coin, network, k, "sapling-extfvk");
            }
        }
    }
    Err(bad(match coin {
        ZcashCoin::Zecnero => {
            "not a Zecnero viewing key (expected nuview..., nuivk... or nxview...)"
        }
        ZcashCoin::Zcash => "not a Zcash viewing key (expected uview..., uivk... or zxviews...)",
    }))
}

fn checked(
    coin: ZcashCoin,
    network: Network,
    mut k: ViewingKeys,
    encoding: &'static str,
) -> Result<DecodedKey> {
    // No Sapling note can exist on this (coin, network): its Sapling item is not scanned.
    // Zecnero Mainnet is Orchard only (Sapling never allowed); Zcash keeps Sapling through
    // Nu6.3/Nu7, so its Sapling items stay (they are scanned from Sapling activation).
    let policy = CoinPolicy::new(coin, network);
    let sapling_ever = policy
        .sapling_from_height()
        .is_some_and(|h| policy.sapling_allowed_at(h));
    if !sapling_ever {
        k.sapling = None;
        if k.orchard.is_none() && k.pq_receivers.is_none() {
            return Err(bad(format!(
                "{} {network} is Orchard only and this key has no Orchard item; import the unified viewing key \
                 (`viewing-key`) of a {network} wallet",
                coin_name(coin)
            )));
        }
    }
    if k.sapling.is_none() && k.orchard.is_none() && k.pq_receivers.is_none() {
        return Err(bad(
            "the key has no Sapling or Orchard item; transparent viewing keys are not supported",
        ));
    }
    Ok(DecodedKey { keys: k, encoding })
}

/// The warnings the CLI prints before a viewing key (API v4.2).
pub const FULL_KEY_WARNING: &str = "A FULL viewing key shows everything this wallet receives and sends: every \
incoming and outgoing amount, memo and address, and the exact balance, now and for all past and future \
transactions. It cannot spend. Anyone who has it can watch this wallet forever: give it only to systems you \
control (an exchange's cold watch-only view, an auditor), never paste it into a website, and store it like a \
password.";

pub const INCOMING_KEY_WARNING: &str = "An INCOMING viewing key shows every payment this wallet receives on its \
addresses (amount, memo, receiving address), now and for all past and future transactions. It does not show \
spends, change or outgoing payments, and it cannot spend. Use it for a deposit watcher; keep it private, as \
it reveals every deposit.";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchard_pool::OrchardKeys;
    use crate::sapling::SaplingKeys;
    use crate::params::ZcashCoin::{Zecnero as ZMR, Zcash as ZEC};

    const ABANDON: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    fn keys(coin: ZcashCoin, net: Network) -> (SaplingKeys, OrchardKeys, ViewingKeys) {
        let seed = crate::keys::SeedPhrase::parse(ABANDON).unwrap().to_seed();
        let s = SaplingKeys::from_seed(coin, net, &seed[..]);
        let o = OrchardKeys::from_seed(coin, net, &seed[..]).unwrap();
        let v = ViewingKeys::full(s.dfvk.clone(), o.fvk.clone());
        (s, o, v)
    }

    #[test]
    fn prefixes_per_network() {
        for (net, f, i, x) in [
            (Network::Mainnet, "nuview1", "nuivk1", "nxviews1"),
            (
                Network::Testnet,
                "nuviewtest1",
                "nuivktest1",
                "nxviewtestsapling1",
            ),
            (
                Network::Regtest,
                "nuviewregtest1",
                "nuivkregtest1",
                "nxviewregtestsapling1",
            ),
        ] {
            let (s, _, v) = keys(ZMR, net);
            let ufvk = v.encode_ufvk(ZMR, net).unwrap();
            let uivk = v.encode_uivk(ZMR, net).unwrap();
            #[allow(deprecated)]
            let xfvk = encode_sapling_extfvk(ZMR, net, &s.xsk.to_extended_full_viewing_key());
            assert!(ufvk.starts_with(f), "{ufvk}");
            assert!(uivk.starts_with(i), "{uivk}");
            assert!(xfvk.starts_with(x), "{xfvk}");
            assert!(v.encode_sapling_uivk(ZMR, net).unwrap().starts_with(i));
            let bare = v.encode_sapling_ivk(ZMR, net).unwrap();
            assert!(
                bare.starts_with(&format!("{}1", sapling_ivk_hrp(ZMR, net))),
                "{bare}"
            );
            // Not importable: no diversifier key.
            assert!(
                matches!(decode(ZMR, net, &bare), Err(WalletError::InvalidKey(m)) if m.contains("diversifier"))
            );
        }
        // The spec's HRPs for Mainnet and the Testnet.
        assert_eq!(
            (
                sapling_ivk_hrp(ZMR, Network::Mainnet),
                sapling_ivk_hrp(ZMR, Network::Testnet)
            ),
            ("nivks", "nivktestsapling")
        );
    }

    #[test]
    fn roundtrip_full_and_incoming() {
        let net = Network::Testnet;
        let (s, o, v) = keys(ZMR, net);
        // UFVK: both pools, full; same addresses, nullifier keys and change addresses.
        let d = decode(ZMR, net, &v.encode_ufvk(ZMR, net).unwrap()).unwrap();
        assert_eq!(d.encoding, "ufvk");
        assert_eq!(d.keys.scope(), ViewScope::Full);
        assert_eq!(d.keys.sapling_dfvk().unwrap().to_bytes(), s.dfvk.to_bytes());
        assert_eq!(d.keys.orchard_fvk().unwrap().to_bytes(), o.fvk.to_bytes());
        for j in [0u128, 1, 7, 1000] {
            assert_eq!(
                d.keys.sapling_address_from(j).unwrap(),
                s.address_from(j).unwrap()
            );
            assert_eq!(d.keys.orchard_address(j).unwrap(), o.address(j).unwrap());
        }
        assert_eq!(d.keys.sapling_change_address(), Some(s.change_address()));
        // UIVK: incoming only, same external addresses, attribution by index works, no change
        // address, no nullifier key, no outgoing keys.
        let d = decode(ZMR, net, &v.encode_uivk(ZMR, net).unwrap()).unwrap();
        assert_eq!((d.encoding, d.keys.scope()), ("uivk", ViewScope::Incoming));
        let (j, a) = s.address_from(5).unwrap();
        assert_eq!(d.keys.sapling_address_from(5).unwrap(), (j, a));
        assert_eq!(d.keys.sapling_index_of(&a), Some((j, Scope::External)));
        assert_eq!(
            d.keys.sapling_index_of(&s.change_address()),
            None,
            "an IVK does not see change"
        );
        assert_eq!(
            d.keys.orchard_index_of(&o.address(9).unwrap()).map(|x| x.0),
            Some(9)
        );
        assert!(
            d.keys.sapling_change_address().is_none()
                && d.keys.sapling_nk(Scope::External).is_none()
        );
        assert!(d.keys.orchard_ovks().is_empty() && d.keys.encode_ufvk(ZMR, net).is_none());
        // Re-exporting the imported IVK gives the same string.
        assert_eq!(
            d.keys.encode_uivk(ZMR, net).unwrap(),
            v.encode_uivk(ZMR, net).unwrap()
        );
        assert_eq!(
            v.to_incoming().encode_uivk(ZMR, net).unwrap(),
            v.encode_uivk(ZMR, net).unwrap()
        );
        // Sapling extfvk (zcashd format): Sapling only.
        #[allow(deprecated)]
        let x = encode_sapling_extfvk(ZMR, net, &s.xsk.to_extended_full_viewing_key());
        let d = decode(ZMR, net, &x).unwrap();
        assert_eq!(d.encoding, "sapling-extfvk");
        assert_eq!(d.keys.sapling_dfvk().unwrap().to_bytes(), s.dfvk.to_bytes());
        assert!(d.keys.orchard.is_none());
        // Sapling-only UIVK.
        let d = decode(ZMR, net, &v.encode_sapling_uivk(ZMR, net).unwrap()).unwrap();
        assert!(d.keys.orchard.is_none() && d.keys.sapling.is_some());
        // The bare Sapling IVK is the 32-byte ivk of the external scope, as in the UIVK item.
        let bare = v.encode_sapling_ivk(ZMR, net).unwrap();
        let p = bech32::primitives::decode::CheckedHrpstring::new::<bech32::Bech32>(&bare).unwrap();
        let bytes: Vec<u8> = p.byte_iter().collect();
        assert_eq!(bytes, s.dfvk.to_external_ivk().to_bytes()[32..].to_vec());
        assert_eq!(bytes, s.dfvk.to_ivk(Scope::External).to_repr().to_vec());
    }

    #[test]
    fn refusals() {
        let (s, _, v) = keys(ZMR, Network::Testnet);
        let t = v.encode_ufvk(ZMR, Network::Testnet).unwrap();
        assert!(matches!(
            decode(ZMR, Network::Mainnet, &t),
            Err(WalletError::WrongNetwork { .. })
        ));
        assert!(matches!(
            decode(ZMR, Network::Regtest, &v.encode_uivk(ZMR, Network::Testnet).unwrap()),
            Err(WalletError::WrongNetwork { .. })
        ));
        #[allow(deprecated)]
        let x = encode_sapling_extfvk(ZMR, Network::Testnet, &s.xsk.to_extended_full_viewing_key());
        assert!(matches!(
            decode(ZMR, Network::Mainnet, &x),
            Err(WalletError::WrongNetwork { .. })
        ));
        for z in [
            "uview1qqqqqqqqqqqqq",
            "uivk1abc",
            "zxviews1qqqqqq",
            "zmr-secret-extended-key-main1qqqq",
            "nmH2sBPxwa1KyUGqPf37WMsk9ZQrWM7uZ67",
            "",
        ] {
            assert!(
                matches!(decode(ZMR, Network::Mainnet, z), Err(WalletError::InvalidKey(_))),
                "{z}"
            );
        }
        // A one-character change breaks the checksum.
        let mut broken = t.clone();
        let last = broken.pop().unwrap();
        broken.push(if last == 'q' { 'p' } else { 'q' });
        assert!(decode(ZMR, Network::Testnet, &broken).is_err());
    }

    /// Fixed vectors for the BIP-39 "abandon ... about" seed (Mainnet, coin type 8733), so a
    /// change of derivation or encoding cannot pass unnoticed. Generated by this code (there
    /// is no independent Zecnero implementation); the Sapling and Orchard parts are checked
    /// against the library's own ZIP-32 derivation in `roundtrip_full_and_incoming`.
    #[test]
    fn mainnet_keys_are_used_for_orchard_only() {
        let net = Network::Mainnet;
        let (_, o, v) = keys(ZMR, net);
        // A Mainnet key with a Sapling item is used for its Orchard item alone.
        for s in [v.encode_ufvk(ZMR, net).unwrap(), v.encode_uivk(ZMR, net).unwrap()] {
            let d = decode(ZMR, net, &s).unwrap();
            assert!(d.keys.sapling.is_none(), "{s}");
            assert_eq!(d.keys.orchard_address(3), Some(o.address(3).unwrap()));
        }
        // Sapling-only keys have nothing to scan on Mainnet.
        assert!(matches!(
            decode(ZMR, net, &v.encode_sapling_uivk(ZMR, net).unwrap()),
            Err(WalletError::InvalidKey(_))
        ));
        #[allow(deprecated)]
        let x = encode_sapling_extfvk(ZMR, net, &keys(ZMR, net).0.xsk.to_extended_full_viewing_key());
        assert!(matches!(decode(ZMR, net, &x), Err(WalletError::InvalidKey(_))));
        // The Orchard-only export round-trips with one item.
        let only = ViewingKeys::orchard_only(o.fvk.clone());
        let u = only.encode_ufvk(ZMR, net).unwrap();
        let (_rev, parsed) =
            unified::Ufvk::decode_with_hrp(net.params().hrp_unified_fvk(), &u).unwrap();
        assert_eq!(parsed.items().len(), 1);
        assert!(only.encode_sapling_uivk(ZMR, net).is_none() && only.encode_sapling_ivk(ZMR, net).is_none());
        // The Testnet keeps both items.
        let t = keys(ZMR, Network::Testnet).2;
        assert!(
            decode(ZMR, Network::Testnet, &t.encode_ufvk(ZMR, Network::Testnet).unwrap())
                .unwrap()
                .keys
                .sapling
                .is_some()
        );
    }

    #[test]
    fn mainnet_vectors_are_stable() {
        let (_, _, v) = keys(ZMR, Network::Mainnet);
        assert_eq!(v.encode_ufvk(ZMR, Network::Mainnet).unwrap(), MAINNET_UFVK);
        assert_eq!(v.encode_uivk(ZMR, Network::Mainnet).unwrap(), MAINNET_UIVK);
    }

    /// ZEC viewing keys: the Zcash prefixes (`uview`/`uivk`/`zxviews`, bare `zivks`),
    /// round-trip under coin type 133, Sapling items kept on ZEC Mainnet (no Orchard-only
    /// rule), and the other coin's prefixes refused.
    #[test]
    fn zcash_viewing_keys_prefixes_and_roundtrip() {
        for (net, f, i, x) in [
            (Network::Mainnet, "uview1", "uivk1", "zxviews1"),
            (Network::Testnet, "uviewtest1", "uivktest1", "zxviewtestsapling1"),
        ] {
            let (s, o, v) = keys(ZEC, net);
            let ufvk = v.encode_ufvk(ZEC, net).unwrap();
            let uivk = v.encode_uivk(ZEC, net).unwrap();
            #[allow(deprecated)]
            let xfvk = encode_sapling_extfvk(ZEC, net, &s.xsk.to_extended_full_viewing_key());
            assert!(ufvk.starts_with(f), "{ufvk}");
            assert!(uivk.starts_with(i), "{uivk}");
            assert!(xfvk.starts_with(x), "{xfvk}");
            // Round-trip and same keys.
            let d = decode(ZEC, net, &ufvk).unwrap();
            assert_eq!(d.encoding, "ufvk");
            assert_eq!(d.keys.orchard_fvk().unwrap().to_bytes(), o.fvk.to_bytes());
            assert_eq!(d.keys.sapling_dfvk().unwrap().to_bytes(), s.dfvk.to_bytes());
            let d = decode(ZEC, net, &uivk).unwrap();
            assert_eq!(d.encoding, "uivk");
            let d = decode(ZEC, net, &xfvk).unwrap();
            assert_eq!(d.encoding, "sapling-extfvk");
            let bare = v.encode_sapling_ivk(ZEC, net).unwrap();
            assert_eq!(sapling_ivk_hrp(ZEC, net), if net == Network::Mainnet { "zivks" } else { "zivktestsapling" });
            assert!(bare.starts_with(&format!("{}1", sapling_ivk_hrp(ZEC, net))), "{bare}");
            assert!(
                matches!(decode(ZEC, net, &bare), Err(WalletError::InvalidKey(m)) if m.contains("diversifier"))
            );
            // The other coin's prefixes are refused, not silently accepted.
            let z = keys(ZMR, net).2;
            assert!(matches!(
                decode(ZEC, net, &z.encode_ufvk(ZMR, net).unwrap()),
                Err(WalletError::InvalidKey(m)) if m.contains("Zecnero")
            ));
            assert!(matches!(
                decode(ZMR, net, &v.encode_ufvk(ZEC, net).unwrap()),
                Err(WalletError::InvalidKey(m)) if m.contains("Zcash")
            ));
        }
        // ZEC Mainnet is not Orchard-only: a Sapling-only key is importable there.
        let (_, _, v) = keys(ZEC, Network::Mainnet);
        assert!(decode(ZEC, Network::Mainnet, &v.encode_sapling_uivk(ZEC, Network::Mainnet).unwrap()).is_ok());
        // Wrong network of the same coin.
        assert!(matches!(
            decode(ZEC, Network::Mainnet, &v.encode_ufvk(ZEC, Network::Testnet).unwrap()),
            Err(WalletError::WrongNetwork { .. })
        ));
    }

    // ---- ZEC Revision 2 post-quantum P2SH (ZIP 273 / ZIP 333) ----

    fn synthetic_pq() -> unified::PqP2shReceivers {
        unified::PqP2shReceivers::from_receivers(&[unified::PqP2shReceiver::from_parts(
            unified::PqScheme::BONSAI,
            [0x11; 32],
        )])
        .expect("a one-entry list is non-empty")
    }

    /// ZIP 333 under the Initial restrictions: the external scope, index 0, Bonsai regular
    /// mode. The seed is the all-abandon test phrase (no real keys).
    #[test]
    fn zec_seeded_wallet_derives_one_pq_receiver_at_index_zero() {
        let seed = crate::keys::SeedPhrase::parse(ABANDON).unwrap().to_seed();
        let z = ViewingKeys::seed_pq_receivers(ZEC, Network::Mainnet, &seed[..])
            .unwrap()
            .expect("ZEC gets a PQ receiver");
        let list: Vec<_> = z.receivers().collect();
        assert_eq!(list.len(), 1, "Initial restrictions: one index-0 receiver");
        assert_eq!(list[0].scheme(), unified::PqScheme::BONSAI);
        // Deterministic for a seed, and the same on Testnet (same coin type as Regtest).
        let t = ViewingKeys::seed_pq_receivers(ZEC, Network::Testnet, &seed[..])
            .unwrap()
            .unwrap();
        let t2 = ViewingKeys::seed_pq_receivers(ZEC, Network::Testnet, &seed[..])
            .unwrap()
            .unwrap();
        assert_eq!(t.as_bytes(), t2.as_bytes());
        assert_ne!(t.as_bytes(), z.as_bytes(), "Mainnet and Testnet coin types differ");
        // A different seed gives a different receiver.
        let other = crate::keys::SeedPhrase::parse(
            "legal winner thank year wave sausage worth useful legal winner thank yellow",
        )
        .unwrap()
        .to_seed();
        let o = ViewingKeys::seed_pq_receivers(ZEC, Network::Mainnet, &other[..])
            .unwrap()
            .unwrap();
        assert_ne!(o.as_bytes(), z.as_bytes());
        // Zecnero has no post-quantum support: never a receiver.
        assert!(ViewingKeys::seed_pq_receivers(ZMR, Network::Mainnet, &seed[..])
            .unwrap()
            .is_none());
        assert!(ViewingKeys::seed_pq_receivers(ZMR, Network::Testnet, &seed[..])
            .unwrap()
            .is_none());
    }

    #[test]
    fn zec_r2_uivk_carries_the_pq_list_and_roundtrips() {
        let seed = crate::keys::SeedPhrase::parse(ABANDON).unwrap().to_seed();
        let net = Network::Testnet;
        let s = SaplingKeys::from_seed(ZEC, net, &seed[..]);
        let o = OrchardKeys::from_seed(ZEC, net, &seed[..]).unwrap();
        let pq = ViewingKeys::seed_pq_receivers(ZEC, net, &seed[..]).unwrap();
        let list = pq.expect("ZEC Testnet derives a PQ receiver");
        // ZIP 273: PQ beside Sapling is refused by the codec, so the R2 UIVK is built
        // from the Orchard and PQ items alone (no Sapling).
        let v = ViewingKeys::from_r2_uivk(Some(o.fvk.clone().to_ivk(Scope::External)), None, Some(list.clone()));
        let uivk = v.encode_uivk(ZEC, net).unwrap();
        assert!(uivk.starts_with("uvitest1"), "R2 UIVK HRP: {uivk}");
        let d = decode(ZEC, net, &uivk).unwrap();
        assert_eq!(d.encoding, "uivk");
        let got = d.keys.pq_receivers.as_ref().expect("the PQ list round-trips");
        assert_eq!(got.as_bytes(), list.as_bytes());
        assert_eq!(d.keys.scope(), ViewScope::Incoming);
        // Exporting the imported key again is the same string.
        assert_eq!(d.keys.encode_uivk(ZEC, net).unwrap(), uivk);
    }

    /// Regression: the R2 UIVK's omitted index mapping means index 0 maps to the one entry.
    /// The seeded list must stay a single index-0 entry, and nothing beyond index 0 may resolve.
    #[test]
    fn zec_r2_uivk_pq_list_is_one_entry_mapped_at_index_zero() {
        let seed = crate::keys::SeedPhrase::parse(ABANDON).unwrap().to_seed();
        let net = Network::Testnet;
        let o = OrchardKeys::from_seed(ZEC, net, &seed[..]).unwrap();
        let list = ViewingKeys::seed_pq_receivers(ZEC, net, &seed[..]).unwrap().unwrap();
        let v = ViewingKeys::from_r2_uivk(Some(o.fvk.clone().to_ivk(Scope::External)), None, Some(list));
        let uivk = v.encode_uivk(ZEC, net).unwrap();
        let d = decode(ZEC, net, &uivk).unwrap();
        let got = d.keys.pq_receivers.as_ref().expect("the PQ list round-trips");
        assert_eq!(got.receivers().count(), 1, "one entry: index 0 is the only receiver");
        assert!(got.get(0).is_some(), "omitted mapping: index 0 maps to the entry");
        assert!(got.get(1).is_none(), "no other index resolves");
        // The export never gains an explicit mapping item: the same key re-encodes identically.
        assert_eq!(d.keys.encode_uivk(ZEC, net).unwrap(), uivk);
    }

    #[test]
    fn zec_r2_uivk_sign_holder_with_sapling_keeps_r0_and_no_pq_item() {
        // A plain seeded ZEC Testnet key (with Sapling) stays Revision 0 and has no PQ item,
        // because ZIP 273 forbids Sapling beside a PQ receiver.
        let (_, _, v) = keys(ZEC, Network::Testnet);
        let uivk = v.encode_uivk(ZEC, Network::Testnet).unwrap();
        assert!(uivk.starts_with("uivktest1"), "{uivk}");
        assert!(decode(ZEC, Network::Testnet, &uivk).unwrap().keys.pq_receivers.is_none());
        // A Zecnero key is never voicen Revision 2, with or without a list.
        let (_, _, z) = keys(ZMR, Network::Testnet);
        let zuivk = z.encode_uivk(ZMR, Network::Testnet).unwrap();
        assert!(zuivk.starts_with("nuivktest1"), "{zuivk}");
    }

    #[test]
    fn pq_list_beside_sapling_is_refused_on_export() {
        let seed = crate::keys::SeedPhrase::parse(ABANDON).unwrap().to_seed();
        let s = SaplingKeys::from_seed(ZEC, Network::Testnet, &seed[..]);
        let o = OrchardKeys::from_seed(ZEC, Network::Testnet, &seed[..]).unwrap();
        let v = ViewingKeys::full_with_pq(s.dfvk.clone(), o.fvk.clone(), Some(synthetic_pq()));
        assert!(
            v.encode_uivk(ZEC, Network::Testnet).is_err()
                || decode(ZEC, Network::Testnet, &v.encode_uivk(ZEC, Network::Testnet).unwrap())
                    .is_err()
        );
    }

    #[test]
    fn zmr_never_encodes_a_pq_list() {
        let seed = crate::keys::SeedPhrase::parse(ABANDON).unwrap().to_seed();
        let o = OrchardKeys::from_seed(ZMR, Network::Testnet, &seed[..]).unwrap();
        let v = ViewingKeys::orchard_only_with_pq(o.fvk.clone(), Some(synthetic_pq()));
        assert!(matches!(
            v.encode_uivk(ZMR, Network::Testnet),
            Err(WalletError::InvalidAddress(_))
        ));
    }

    const MAINNET_UFVK: &str = "nuview1d8kw0xps6tdc00v90ymhape75yt28tuwwxm6qwh3wx3q0dl2pgakdwa8wejezjqtc9e9mtjl6035su93dv4vd8drq7dek53lgkmp6u6c8yhv0m7fwn2n64s207w06uuknn57fmm65nmfxjahatledcqjfdk5kl2y2f997c3fdhlqtl2n34nyyxskrrp9n8q3lwdfmk79uxppvhalltjmug64a3zdshdxhfpveyjmgyupxueta6fdcc0uf9gc4yp4t4jadtadypkhtk9kgh8qx3lmf5npznty09zqmql7ht67zrk293j9d9pa3qm00209xs7a9lzrjcd2vqly9ss5ryfs9zdf4w5jxkqfa6cs3669gcg9q9m0m0znmu2prar9d0fs9zcflrzw2";
    const MAINNET_UIVK: &str = "nuivk184cykq03ssp00rezjc2gej5pa7v6xkemj4uzjey6wwzndsv2xjyqvy6vesm630mxg3x6kslpvpqkzy3qcctzhqq5exe206x0p73l4e9nq57fsswqs6jw6kgzcpl6d7pyu3uatpzv0n4tuj7mdq8ccsprejqk69sy7nck5qcgdp0au7l3nmn25cjzfcwwy2k87jex5hqr3vd2l9tyqej3l2vndre4244rd33easglye4lg8n623p";
}

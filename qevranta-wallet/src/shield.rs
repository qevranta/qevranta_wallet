//! Transactions that touch the Sapling or Orchard pool, built with zcash_primitives'
//! `Builder`, proven with zcash_proofs' `LocalTxProver` (Sapling) and the orchard crate's
//! Halo2 prover under the fixed post-NU6.2 circuit (Orchard), with ZIP-317 fees from the
//! library's `zip317::FeeRule`. After building, the transaction is re-read and every output
//! is checked against the plan: transparent outputs by script and value, shielded outputs by
//! decrypting them with the wallet's outgoing viewing keys. Change goes to the wallet's
//! internal (change) address in the plan's `own_pool`.

use secp256k1::SecretKey;
use serde::{Deserialize, Serialize};
use zcash_primitives::transaction::builder::{BuildConfig, Builder, BundlePadding};
use zcash_primitives::transaction::fees::zip317::FeeRule;
use zcash_primitives::transaction::Transaction;
use zcash_protocol::consensus::BlockHeight;
use zcash_protocol::memo::MemoBytes;
use zcash_protocol::value::Zatoshis as Zats;
use zcash_transparent::address::TransparentAddress;
use zcash_transparent::builder::TransparentSigningSet;
use zcash_transparent::bundle::{OutPoint, TxOut};
use zip32::Scope;

use crate::error::{Result, WalletError};
use crate::keys::{hash160, pubkey_of, Destination};
use crate::orchard_pool::{OrchardKeys, OrchardNoteRec};
use crate::params::Network;
use crate::sapling::{NoteRec, SaplingKeys};
use crate::tx::{txid_to_internal, Coin, FEE_CAP};

/// Where the payment goes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Recipient {
    Transparent(String),
    /// Sapling address string plus memo (512 bytes, hex).
    Sapling {
        address: String,
        memo_hex: String,
    },
    /// The Orchard receiver of a unified address (`address` is the unified address), plus
    /// memo (512 bytes, hex).
    Orchard {
        address: String,
        memo_hex: String,
    },
}

/// The wallet's own shielded pool that receives a shield's amount and a send's change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Pool {
    #[default]
    Sapling,
    Orchard,
    /// The Ironwood pool (ZIP 258), the ZEC shielded pool that takes new value from Nu6.3.
    Ironwood,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ShieldedPlan {
    pub t_inputs: Vec<Coin>,
    /// Sapling notes spent.
    pub notes: Vec<NoteRecKey>,
    /// Orchard notes spent.
    #[serde(default)]
    pub orchard_notes: Vec<NoteRecKey>,
    /// Ironwood notes spent (Nu6.3 onward): the pool's own notes, spent in the
    /// Ironwood bundle. Kept apart from `orchard_notes` so a spend targets the
    /// right pool's anchor and nullifier set.
    #[serde(default)]
    pub ironwood_notes: Vec<NoteRecKey>,
    /// None for shielding (everything goes to the wallet's own address in `own_pool`).
    pub recipient: Option<Recipient>,
    /// What `recipient` receives. The payments in `more` are on top of it.
    pub amount: u64,
    /// Further payments in the same transaction, after `recipient` (API v2.4).
    #[serde(default)]
    pub more: Vec<PlannedPayment>,
    /// To the wallet's internal (change) address in `own_pool`.
    pub change: u64,
    pub fee: u64,
    /// Where a shield's amount and the change go.
    #[serde(default)]
    pub own_pool: Pool,
}

impl ShieldedPlan {
    /// Every payment of the plan, `recipient` first. Empty for a shield.
    pub fn payments(&self) -> Vec<PlannedPayment> {
        let mut all = vec![];
        if let Some(r) = &self.recipient {
            all.push(PlannedPayment {
                recipient: r.clone(),
                amount: self.amount,
            });
        }
        all.extend(self.more.iter().cloned());
        all
    }

    /// What the plan pays out, change and fee excluded.
    pub fn paid(&self) -> u64 {
        self.amount + self.more.iter().map(|p| p.amount).sum::<u64>()
    }

    /// Value the wallet sends to itself (a shield's amount plus change), by pool.
    pub fn to_self(&self) -> u64 {
        self.change
            + if self.recipient.is_none() {
                self.amount
            } else {
                0
            }
    }

    /// The transaction's shape for the ZIP-317 fee.
    pub fn shape(&self) -> Shape {
        let pays = self.payments();
        let count = |f: fn(&Recipient) -> bool| pays.iter().filter(|p| f(&p.recipient)).count();
        let own = usize::from(self.to_self() > 0);
        Shape {
            t_inputs: self.t_inputs.len(),
            t_outputs: count(|r| matches!(r, Recipient::Transparent(_))),
            sapling_spends: self.notes.len(),
            sapling_outputs: count(|r| matches!(r, Recipient::Sapling { .. }))
                + if self.own_pool == Pool::Sapling {
                    own
                } else {
                    0
                },
            orchard_spends: self.orchard_notes.len(),
            ironwood_spends: self.ironwood_notes.len(),
            orchard_outputs: count(|r| matches!(r, Recipient::Orchard { .. }))
                + if matches!(self.own_pool, Pool::Orchard | Pool::Ironwood) {
                    own
                } else {
                    0
                },
        }
    }
}

/// Counts of a transaction's inputs and outputs, before padding. Shielded counts are
/// pool-neutral ("Orchard-family"): which shielded pool they land in is decided by the
/// branch at the target height ([`padded`]), not here — except that `ironwood_spends`
/// is the count that must be spent from the Ironwood pool itself (a note can only be
/// spent in its own pool's bundle, at any height).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shape {
    pub t_inputs: usize,
    pub t_outputs: usize,
    pub sapling_spends: usize,
    pub sapling_outputs: usize,
    pub orchard_spends: usize,
    pub ironwood_spends: usize,
    pub orchard_outputs: usize,
}

/// One payment of a multi-recipient plan (API v2.4).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlannedPayment {
    pub recipient: Recipient,
    pub amount: u64,
}

/// Identifies a note by its nullifier.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NoteRecKey {
    pub nullifier: String,
    pub value: u64,
}

pub struct Built {
    pub txid: String,
    pub raw: Vec<u8>,
    pub expiry_height: u32,
}

fn zats(v: u64) -> Result<Zats> {
    Zats::from_u64(v).map_err(|_| WalletError::Internal("amount out of range".into()))
}

/// A `Builder` for block `target` that produces a v5 transaction under every Zecnero branch.
/// zcash_primitives picks the version from the branch and would pick v6 for NU2's `Nu6_3`
/// (Zcash's NU6.3), which zecnerod refuses; [`crate::params::TX_VERSION`] is proposed instead.
/// Library users (pool, faucet) that build their own transactions should start from this.
pub fn new_builder(
    coin: crate::params::ZcashCoin,
    network: Network,
    target: u32,
    config: BuildConfig,
) -> Result<Builder<crate::params::ZcashParams, ()>> {
    // The branch is selected here (crate::params::branch_id_for): ZMR's variants are
    // not reachable through `BranchId::for_height`, and for ZEC the same function is
    // upstream's rule. The builder's params are the coin's (ZcashParams: the ZMR
    // constants for Zecnero, the upstream ones for Zcash); `propose_version` then
    // validates the coin's transaction version against that branch: Zecnero is v5 on
    // every branch (zcash_primitives would pick v6 for Zcash's NU6.3), ZEC follows
    // upstream (v5 through Nu6.2, v6 from Nu6.3).
    let branch = crate::params::branch_id_for(coin, network, target);
    let mut b = Builder::new_for_branch(
        crate::params::ZcashParams::new(coin, network),
        BlockHeight::from_u32(target),
        config,
        branch,
    );
    b.propose_version::<std::convert::Infallible>(crate::params::tx_version_for_branch(coin, branch))
        .map_err(|e| {
            WalletError::Internal(format!("transaction version for block {target}: {e:?}"))
        })?;
    Ok(b)
}

fn builder(
    coin: crate::params::ZcashCoin,
    network: Network,
    target: u32,
    anchor: sapling::Anchor,
    orchard_anchor: orchard::Anchor,
    ironwood_anchor: Option<orchard::Anchor>,
) -> Result<Builder<crate::params::ZcashParams, ()>> {
    new_builder(
        coin,
        network,
        target,
        BuildConfig::Standard {
            sapling_anchor: Some(anchor),
            orchard_anchor: Some(orchard_anchor),
            ironwood_anchor,
            orchard_padding: BundlePadding::DEFAULT,
            ironwood_padding: BundlePadding::DEFAULT,
        },
    )
}

/// Sapling outputs, Orchard actions and Ironwood actions of a transaction of this shape
/// once padded, as zcash_primitives' builder pads them: a bundle with a spend gets at
/// least two outputs or actions, the dummies indistinguishable from real ones.
///
/// The shielded counts in [`Shape`] are pool-neutral. Which pool they land in is decided
/// here by the branch at `target`: from Nu6.3 the Orchard pool is spend-only and new
/// shielded value goes to Ironwood (ZIP 258/ZIP 229), so the Orchard *outputs* move to
/// the Ironwood action count and the Orchard *spends* stay in the Orchard bundle.
fn padded(
    coin: crate::params::ZcashCoin,
    network: Network,
    target: u32,
    shape: &Shape,
) -> Result<(usize, usize, usize)> {
    let e = |x: &str| WalletError::Internal(format!("fee: {x}"));
    let sapling_out = sapling::builder::BundleType::DEFAULT
        .num_outputs(shape.sapling_spends, shape.sapling_outputs)
        .map_err(e)?;
    let branch = crate::params::branch_id_for(coin, network, target);
    let version = zcash_primitives::transaction::components::orchard::bundle_version_for_branch(
        branch,
        orchard::ValuePool::Orchard,
    )
    .ok_or_else(|| e("no Orchard bundle version for this branch"))?;
    // Ironwood exists on this branch: new shielded value is Ironwood actions.
    let ironwood_active = zcash_primitives::transaction::components::orchard::bundle_version_for_branch(
        branch,
        orchard::ValuePool::Ironwood,
    )
    .is_some();
    let (orchard_outputs, ironwood_outputs) = if ironwood_active {
        (0, shape.orchard_outputs)
    } else {
        (shape.orchard_outputs, 0)
    };
    // Qevranta: the Orchard builder counts only its own spends, and an Ironwood note can
    // only be spent in the Ironwood bundle (each pool has its own anchor and nullifier
    // set). `shape.ironwood_spends` is the Ironwood notes' count and `shape.orchard_spends`
    // the Orchard notes' — `Shape::shape` sets them from the plan's two lists — so each
    // builder is given its own pool's spends (ZIP 258: the builders' `get_fee` reads the
    // two counts separately, and `build` checks that the fee agrees).
    let ironwood_spends = if ironwood_active { shape.ironwood_spends } else { 0 };
    let orchard_spends = shape.orchard_spends;
    let orchard_actions = orchard::builder::BundleType::DEFAULT
        .num_actions(version.default_flags(), orchard_spends, orchard_outputs)
        .map_err(e)?;
    let ironwood_actions = if ironwood_active {
        let iv = zcash_primitives::transaction::components::orchard::bundle_version_for_branch(
            branch,
            orchard::ValuePool::Ironwood,
        )
        .ok_or_else(|| e("no Ironwood bundle version for this branch"))?;
        orchard::builder::BundleType::DEFAULT
            .num_actions(iv.default_flags(), ironwood_spends, ironwood_outputs)
            .map_err(e)?
    } else {
        0
    };
    Ok((sapling_out, orchard_actions, ironwood_actions))
}

/// The ZIP-317 fee of a transaction of this shape, with Sapling and Orchard padding counted
/// exactly as zcash_primitives' `Builder::get_fee` counts it (`build` checks the two agree).
pub fn zip317_fee(coin: crate::params::ZcashCoin, network: Network, target: u32, shape: &Shape) -> Result<u64> {
    use zcash_primitives::transaction::fees::transparent::InputSize;
    use zcash_primitives::transaction::fees::FeeRule as _;
    let (sapling_out, orchard_actions, ironwood_actions) = padded(coin, network, target, shape)?;
    let fee = FeeRule::standard()
        .fee_required(
            &crate::params::ZcashParams::new(coin, network),
            BlockHeight::from_u32(target),
            (0..shape.t_inputs).map(|_| InputSize::STANDARD_P2PKH),
            (0..shape.t_outputs).map(|_| 34),
            shape.sapling_spends,
            sapling_out,
            orchard_actions,
            ironwood_actions,
        )
        .map_err(|x| WalletError::Internal(format!("fee: {x:?}")))?;
    Ok(fee.into_u64())
}

/// zecnerod's largest transaction (zebra-chain `MAX_BLOCK_BYTES`), in bytes. Its RPC server
/// takes a request body of twice that plus 1,024 bytes: one such transaction as hex.
pub const MAX_TX_BYTES: u64 = 2_000_000;

/// An upper bound on the size of a v5 transaction of this shape, in bytes, padded as
/// [`zip317_fee`] pads it (Zcash protocol specification section 7.1, transaction encoding).
/// An Orchard action is about 3.2 KB with its share of the proof, so Orchard spends are what
/// make a transaction large.
pub fn estimated_size(coin: crate::params::ZcashCoin, network: Network, target: u32, shape: &Shape) -> Result<u64> {
    // Header, counts, value balances, anchors, flags and binding signatures, with room to spare.
    const FIXED: u64 = 512;
    const T_INPUT: u64 = crate::tx::P2PKH_INPUT_SIZE;
    const T_OUTPUT: u64 = crate::tx::P2PKH_OUTPUT_SIZE;
    // cv, nullifier and rk (32 bytes each), the Groth16 proof (192) and spendAuthSig (64).
    const SAPLING_SPEND: u64 = 352;
    // cv, cmu and the ephemeral key (32 each), the two ciphertexts (580 + 80), the proof (192).
    const SAPLING_OUTPUT: u64 = 948;
    // cv, nullifier, rk, cmx and the ephemeral key (32 each), the ciphertexts (580 + 80) and
    // spendAuthSig (64), plus the action's share of the Halo 2 proof (2,720 + 2,272 per action).
    const ORCHARD_ACTION: u64 = 884 + 2_272;
    const ORCHARD_PROOF: u64 = 2_720;
    let (sapling_out, orchard_actions, ironwood_actions) = padded(coin, network, target, shape)?;
    let orchard = match orchard_actions as u64 {
        0 => 0,
        n => ORCHARD_PROOF + n * ORCHARD_ACTION,
    };
    // Ironwood actions are the same action shape (shared proof), in their own bundle.
    let ironwood = match ironwood_actions as u64 {
        0 => 0,
        n => ORCHARD_PROOF + n * ORCHARD_ACTION,
    };
    Ok(FIXED
        + shape.t_inputs as u64 * T_INPUT
        + shape.t_outputs as u64 * T_OUTPUT
        + shape.sapling_spends as u64 * SAPLING_SPEND
        + sapling_out as u64 * SAPLING_OUTPUT
        + orchard
        + ironwood)
}

fn memo_of(memo_hex: &str) -> Result<MemoBytes> {
    MemoBytes::from_bytes(&hex::decode(memo_hex).map_err(|_| WalletError::Internal("memo".into()))?)
        .map_err(|_| WalletError::Internal("memo".into()))
}

/// The Orchard receiver of a unified address.
pub fn orchard_receiver(
    coin: crate::params::ZcashCoin,
    network: Network,
    address: &str,
) -> Result<orchard::Address> {
    crate::orchard_pool::decode_unified(coin, network, address)?
        .and_then(|r| r.orchard)
        .ok_or_else(|| WalletError::InvalidAddress(format!("{address} has no Orchard receiver")))
}

/// Builds, proves, signs and verifies a transaction that touches a shielded pool.
/// `sapling_allowed` is false where the network has no Sapling (Mainnet, Orchard only, or a
/// Regtest node with `orchard_only`): a plan with a Sapling spend or output is refused, and
/// so is a built transaction that carries a Sapling bundle. `prover` (the Sapling
/// parameters) is needed only for a plan with a Sapling spend or output; without one it may
/// be None, so Orchard and transparent payments need no Sapling parameters.
#[allow(clippy::too_many_arguments)]
pub fn build(
    coin: crate::params::ZcashCoin,
    network: Network,
    target: u32,
    expiry: u32,
    sapling_allowed: bool,
    plan: &ShieldedPlan,
    notes: &[NoteRec],
    anchor: sapling::Anchor,
    orchard_notes: &[OrchardNoteRec],
    orchard_anchor: orchard::Anchor,
    ironwood_notes: &[OrchardNoteRec],
    ironwood_anchor: Option<orchard::Anchor>,
    keys: &SaplingKeys,
    okeys: &OrchardKeys,
    t_key_for: &dyn Fn(&str) -> Option<SecretKey>,
    prover: Option<&zcash_proofs::prover::LocalTxProver>,
) -> Result<Built> {
    let in_total: u64 = plan.t_inputs.iter().map(|c| c.value).sum::<u64>()
        + plan.notes.iter().map(|n| n.value).sum::<u64>()
        + plan.orchard_notes.iter().map(|n| n.value).sum::<u64>()
        // Qevranta: Ironwood notes (ZIP 258, ZEC from Nu6.3) are spendable inputs
        // like Orchard ones; the selector counts them in `total`, so the balance
        // check must too or an Ironwood-spending plan never balances.
        + plan.ironwood_notes.iter().map(|n| n.value).sum::<u64>();
    if in_total != plan.paid() + plan.change + plan.fee {
        return Err(WalletError::Internal(
            "shielded plan does not balance".into(),
        ));
    }
    if plan.fee > FEE_CAP {
        return Err(WalletError::FeeCapExceeded {
            fee: plan.fee,
            cap: FEE_CAP,
        });
    }
    if expiry < target {
        return Err(WalletError::Internal(
            "expiry before the target block".into(),
        ));
    }
    let shape = plan.shape();
    if (shape.orchard_spends > 0 || shape.orchard_outputs > 0)
        && !crate::params::CoinPolicy::new(coin, network).orchard_at(target)
    {
        return Err(WalletError::Refused(
            "no Orchard before the network upgrade NU1".into(),
        ));
    }
    // Ironwood (ZIP 258, Nu6.3): from this height the Orchard pool is spend-only
    // (`valueBalanceOrchard >= 0`). A transaction with Orchard notes spends them
    // from Orchard and puts any new shielded value in the Ironwood pool. `shape`
    // counts those outputs in `orchard_outputs` (pool-neutral, "Orchard-family");
    // `build` routes each of them to `add_ironwood_output` when `to_ironwood`
    // (below, `ironwood_anchor.is_some()`), so nothing is refused here: an Orchard
    // output DOES become an Ironwood output on this branch. `ironwood_anchor` is
    // Some exactly when the caller found the pool active at `target`.
    let ironwood_active = crate::params::CoinPolicy::new(coin, network).ironwood_at(target);
    if (shape.orchard_spends > 0 || shape.orchard_outputs > 0) && ironwood_active && ironwood_anchor.is_none() {
        return Err(WalletError::Internal(
            "Ironwood is active but no Ironwood anchor was supplied".into(),
        ));
    }
    if (shape.sapling_spends > 0 || shape.sapling_outputs > 0) && !sapling_allowed {
        return Err(WalletError::OrchardOnly(
            "this network has no Sapling: the payment would spend or create a Sapling note".into(),
        ));
    }
    if (shape.sapling_spends > 0 || shape.sapling_outputs > 0)
        && crate::params::CoinPolicy::new(coin, network).sapling_expiry(target, expiry) != Some(expiry)
    {
        return Err(WalletError::OrchardOnly(format!(
            "a transaction with Sapling notes expiring at block {expiry} could be mined where the network is Orchard only"
        )));
    }
    if (shape.sapling_spends > 0 || shape.sapling_outputs > 0) && prover.is_none() {
        return Err(WalletError::Internal(
            "a Sapling spend or output needs the Sapling parameters".into(),
        ));
    }
    let mut b = builder(coin, network, target, anchor, orchard_anchor, ironwood_anchor)?
        .with_expiry_height(BlockHeight::from_u32(expiry));
    let mut signing = TransparentSigningSet::new();
    for c in &plan.t_inputs {
        let sk = t_key_for(&c.address)
            .ok_or_else(|| WalletError::Internal(format!("no key for {}", c.address)))?;
        let pk = pubkey_of(&sk);
        signing.add_key(sk);
        let tx_out = TxOut::new(
            zats(c.value)?,
            TransparentAddress::PublicKeyHash(hash160(&pk))
                .script()
                .into(),
        );
        b.add_transparent_p2pkh_input(pk, OutPoint::new(txid_to_internal(&c.txid)?, c.vout), tx_out)
            .map_err(|e| WalletError::Internal(format!("input: {e:?}")))?;
    }
    for k in &plan.notes {
        let rec = notes
            .iter()
            .find(|n| n.nullifier == k.nullifier && n.spent_in.is_none() && n.value == k.value)
            .ok_or_else(|| {
                WalletError::PreviewStale("a shielded note is no longer spendable".into())
            })?;
        let w = rec.witness()?;
        if sapling::Anchor::from(w.root()) != anchor {
            return Err(WalletError::Internal(
                "note witness does not match the anchor".into(),
            ));
        }
        let path = w
            .path()
            .ok_or_else(|| WalletError::Internal("empty witness".into()))?;
        let scope = if rec.internal {
            Scope::Internal
        } else {
            Scope::External
        };
        b.add_sapling_spend::<std::convert::Infallible>(keys.fvk(scope), rec.note()?, path)
            .map_err(|e| WalletError::Internal(format!("spend: {e:?}")))?;
    }
    for k in &plan.orchard_notes {
        let rec = orchard_notes
            .iter()
            .find(|n| n.nullifier == k.nullifier && n.spent_in.is_none() && n.value == k.value)
            .ok_or_else(|| {
                WalletError::PreviewStale("an Orchard note is no longer spendable".into())
            })?;
        let note = rec.note()?;
        // The stored note must be ours and match its recorded nullifier.
        if hex::encode(note.nullifier(&okeys.fvk).to_bytes()) != rec.nullifier {
            return Err(WalletError::Internal(
                "Orchard note does not match its nullifier".into(),
            ));
        }
        let w = rec.witness()?;
        if orchard::Anchor::from(w.root()) != orchard_anchor {
            return Err(WalletError::Internal(
                "Orchard note witness does not match the anchor".into(),
            ));
        }
        let path: orchard::tree::MerklePath = w
            .path()
            .ok_or_else(|| WalletError::Internal("empty Orchard witness".into()))?
            .into();
        if path.root(orchard::note::ExtractedNoteCommitment::from(
            note.commitment(),
        )) != orchard_anchor
        {
            return Err(WalletError::Internal(
                "Orchard witness is not for this note".into(),
            ));
        }
        b.add_orchard_spend::<std::convert::Infallible>(okeys.fvk.clone(), note, path)
            .map_err(|e| WalletError::Internal(format!("Orchard spend: {e:?}")))?;
    }
    // Ironwood spends: the Ironwood pool's own notes (NoteVersion::V3), against
    // the Ironwood anchor. The builder refuses a non-V3 note here.
    if !plan.ironwood_notes.is_empty() {
        let ianchor = ironwood_anchor.ok_or_else(|| {
            WalletError::Internal("Ironwood spend planned but Ironwood is not active".into())
        })?;
        for k in &plan.ironwood_notes {
            let rec = ironwood_notes
                .iter()
                .find(|n| n.nullifier == k.nullifier && n.spent_in.is_none() && n.value == k.value)
                .ok_or_else(|| {
                    WalletError::PreviewStale("an Ironwood note is no longer spendable".into())
                })?;
            let note = rec.note()?;
            if hex::encode(note.nullifier(&okeys.fvk).to_bytes()) != rec.nullifier {
                return Err(WalletError::Internal(
                    "Ironwood note does not match its nullifier".into(),
                ));
            }
            let w = rec.witness()?;
            if orchard::Anchor::from(w.root()) != ianchor {
                return Err(WalletError::Internal(
                    "Ironwood note witness does not match the anchor".into(),
                ));
            }
            let path: orchard::tree::MerklePath = w
                .path()
                .ok_or_else(|| WalletError::Internal("empty Ironwood witness".into()))?
                .into();
            if path.root(orchard::note::ExtractedNoteCommitment::from(
                note.commitment(),
            )) != ianchor
            {
                return Err(WalletError::Internal(
                    "Ironwood witness is not for this note".into(),
                ));
            }
            b.add_ironwood_spend::<std::convert::Infallible>(okeys.fvk.clone(), note, path)
                .map_err(|e| WalletError::Internal(format!("Ironwood spend: {e:?}")))?;
        }
    }
    let ext_ovk = keys.ovk(Scope::External);
    let int_ovk = keys.ovk(Scope::Internal);
    let own = keys.change_address();
    let o_ext_ovk = okeys.ovk(orchard::keys::Scope::External);
    let o_int_ovk = okeys.ovk(orchard::keys::Scope::Internal);
    let o_own = okeys.change_address();
    // From Nu6.3 the Orchard pool is spend-only: new shielded value (our own
    // change, a shield's destination, a shielded recipient) goes to the
    // Ironwood pool. `ironwood_anchor` is Some exactly when that pool is active.
    let to_ironwood = ironwood_anchor.is_some();
    let add_own = |b: &mut Builder<crate::params::ZcashParams, ()>, v: u64| -> Result<()> {
        match plan.own_pool {
            Pool::Sapling => b
                .add_sapling_output::<std::convert::Infallible>(
                    Some(int_ovk),
                    own,
                    zats(v)?,
                    MemoBytes::empty(),
                )
                .map_err(|e| WalletError::Internal(format!("output: {e:?}"))),
            Pool::Ironwood => b
                .add_ironwood_output::<std::convert::Infallible>(
                    Some(o_int_ovk.clone()),
                    o_own,
                    zats(v)?,
                    MemoBytes::empty(),
                )
                .map_err(|e| WalletError::Internal(format!("Ironwood output: {e:?}"))),
            Pool::Orchard if to_ironwood => b
                .add_ironwood_output::<std::convert::Infallible>(
                    Some(o_int_ovk.clone()),
                    o_own,
                    zats(v)?,
                    MemoBytes::empty(),
                )
                .map_err(|e| WalletError::Internal(format!("Ironwood output: {e:?}"))),
            Pool::Orchard => b
                .add_orchard_output::<std::convert::Infallible>(
                    Some(o_int_ovk.clone()),
                    o_own,
                    zats(v)?,
                    MemoBytes::empty(),
                )
                .map_err(|e| WalletError::Internal(format!("Orchard output: {e:?}"))),
        }
    };
    if plan.recipient.is_none() {
        add_own(&mut b, plan.amount)?;
    }
    for p in plan.payments() {
        match &p.recipient {
            Recipient::Transparent(a) => {
                let d = crate::keys::parse_destination(coin, network, a)?;
                b.add_transparent_output(&d.to_transparent(), zats(p.amount)?)
                    .map_err(|e| WalletError::Internal(format!("output: {e:?}")))?;
            }
            Recipient::Sapling { address, memo_hex } => {
                let to = crate::sapling::decode_address(coin, network, address)
                    .ok_or_else(|| WalletError::InvalidAddress(address.clone()))?;
                b.add_sapling_output::<std::convert::Infallible>(
                    Some(ext_ovk),
                    to,
                    zats(p.amount)?,
                    memo_of(memo_hex)?,
                )
                .map_err(|e| WalletError::Internal(format!("output: {e:?}")))?;
            }
            Recipient::Orchard { address, memo_hex } => {
                let to = orchard_receiver(coin, network, address)?;
                if to_ironwood {
                    // Post-Nu6.3: a unified address's Orchard receiver is paid in
                    // the Ironwood pool (ZIP 229: transfers create Ironwood notes).
                    b.add_ironwood_output::<std::convert::Infallible>(
                        Some(o_ext_ovk.clone()),
                        to,
                        zats(p.amount)?,
                        memo_of(memo_hex)?,
                    )
                    .map_err(|e| WalletError::Internal(format!("Ironwood output: {e:?}")))?;
                } else {
                    b.add_orchard_output::<std::convert::Infallible>(
                        Some(o_ext_ovk.clone()),
                        to,
                        zats(p.amount)?,
                        memo_of(memo_hex)?,
                    )
                    .map_err(|e| WalletError::Internal(format!("Orchard output: {e:?}")))?;
                }
            }
        }
    }
    if plan.change > 0 {
        add_own(&mut b, plan.change)?;
    }
    let lib_fee = b
        .get_fee(&FeeRule::standard())
        .map_err(|e| WalletError::Internal(format!("fee: {e:?}")))?
        .into_u64();
    if lib_fee != plan.fee {
        return Err(WalletError::Internal(format!(
            "fee {} differs from ZIP-317 fee {lib_fee}",
            plan.fee
        )));
    }
    let xsks = [keys.xsk.clone(), keys.xsk_internal.clone()];
    let res = match prover {
        Some(p) => b.build(
            &signing,
            &zcash_transparent::builder::NoPqKeys,
            &xsks,
            &[okeys.ask()],
            getrandom::rand_core::UnwrapErr(getrandom::SysRng),
            p,
            p,
            &FeeRule::standard(),
        ),
        None => b.build(
            &signing,
            &zcash_transparent::builder::NoPqKeys,
            &xsks,
            &[okeys.ask()],
            getrandom::rand_core::UnwrapErr(getrandom::SysRng),
            &NoSaplingProver,
            &NoSaplingProver,
            &FeeRule::standard(),
        ),
    }
    .map_err(|e| WalletError::Internal(format!("build: {e:?}")))?;
    let tx = res.transaction();
    let mut raw = Vec::new();
    tx.write(&mut raw)?;
    if u32::from(tx.expiry_height()) != expiry {
        return Err(WalletError::Internal(
            "expiry height differs from the plan".into(),
        ));
    }
    verify(coin, network, target, sapling_allowed, &raw, plan, keys, okeys)?;
    Ok(Built {
        txid: tx.txid().to_string(),
        raw,
        expiry_height: u32::from(tx.expiry_height()),
    })
}

/// The Sapling prover of a build with no Sapling spends or outputs. zcash_primitives'
/// builder takes a prover for every build but uses it only to prove a Sapling bundle, and a
/// transaction without Sapling spends or outputs has none, so no method here is ever called.
pub(crate) struct NoSaplingProver;

impl sapling::prover::SpendProver for NoSaplingProver {
    type Proof = std::convert::Infallible;

    fn prepare_circuit(
        _: sapling::ProofGenerationKey,
        _: sapling::Diversifier,
        _: sapling::Rseed,
        _: sapling::value::NoteValue,
        _: jubjub::Fr,
        _: sapling::value::ValueCommitTrapdoor,
        _: jubjub::Base,
        _: sapling::MerklePath,
    ) -> Option<sapling::circuit::Spend> {
        None
    }

    fn create_proof<R: getrandom::rand_core::Rng>(
        &self,
        _: sapling::circuit::Spend,
        _: &mut R,
    ) -> Self::Proof {
        unreachable!("a build without Sapling spends proves none")
    }

    fn encode_proof(proof: Self::Proof) -> sapling::bundle::GrothProofBytes {
        match proof {}
    }
}

impl sapling::prover::OutputProver for NoSaplingProver {
    type Proof = std::convert::Infallible;

    fn prepare_circuit(
        _: &sapling::keys::EphemeralSecretKey,
        _: sapling::PaymentAddress,
        _: jubjub::Fr,
        _: sapling::value::NoteValue,
        _: sapling::value::ValueCommitTrapdoor,
    ) -> sapling::circuit::Output {
        unreachable!("a build without Sapling outputs proves none")
    }

    fn create_proof<R: getrandom::rand_core::Rng>(
        &self,
        _: sapling::circuit::Output,
        _: &mut R,
    ) -> Self::Proof {
        unreachable!("a build without Sapling outputs proves none")
    }

    fn encode_proof(proof: Self::Proof) -> sapling::bundle::GrothProofBytes {
        match proof {}
    }
}

/// Re-reads the transaction and checks it pays exactly the plan: transparent outputs by
/// script and value; Sapling and Orchard outputs by decrypting every one with the wallet's
/// outgoing viewing keys (each output at most once, no deduplication); the spent notes by
/// nullifier; and the fee from the value balances.
fn verify(
    coin: crate::params::ZcashCoin,
    network: Network,
    target: u32,
    sapling_allowed: bool,
    raw: &[u8],
    plan: &ShieldedPlan,
    keys: &SaplingKeys,
    okeys: &OrchardKeys,
) -> Result<()> {
    let tx = Transaction::read(raw, crate::params::branch_id_for(coin, network, target))
        .map_err(|e| WalletError::Internal(format!("reparse: {e}")))?;
    // Orchard only: no Sapling bundle at all, not even a padded one, and none that could be
    // mined from the Orchard-only height.
    if !sapling_allowed && tx.sapling_bundle().is_some() {
        return Err(WalletError::OrchardOnly(
            "the built transaction has a Sapling bundle on a network without Sapling".into(),
        ));
    }
    let expiry = u32::from(tx.expiry_height());
    if tx.sapling_bundle().is_some()
        && crate::params::CoinPolicy::new(coin, network).sapling_expiry(target, expiry) != Some(expiry)
    {
        return Err(WalletError::OrchardOnly(
            "the built transaction has a Sapling bundle that could be mined where the network is Orchard only".into(),
        ));
    }
    // The branch of the target block; the expiry cap keeps it valid until the tx expires.
    let want = crate::params::branch_id_for(coin, network, target);
    if tx.consensus_branch_id() != want
        || crate::params::branch_id_for(coin, network, u32::from(tx.expiry_height())) != want
        || tx.version() != crate::params::tx_version_for_branch(coin, want)
    {
        return Err(WalletError::Internal("wrong version/branch".into()));
    }
    let t_out: Vec<(Vec<u8>, u64)> = tx
        .transparent_bundle()
        .map(|t| {
            t.vout()
                .iter()
                .map(|o| (o.script_pubkey().0 .0.clone(), o.value().into_u64()))
                .collect()
        })
        .unwrap_or_default();
    let t_in = tx
        .transparent_bundle()
        .map(|t| t.vin().len())
        .unwrap_or(0);
    if t_in != plan.t_inputs.len() {
        return Err(WalletError::Internal(
            "transparent input count mismatch".into(),
        ));
    }
    // Expected transparent outputs, in the order they were added.
    let mut want_t = vec![];
    for p in plan.payments() {
        if let Recipient::Transparent(a) = &p.recipient {
            let d: Destination = crate::keys::parse_destination(coin, network, a)?;
            let script: zcash_transparent::address::Script = d.to_transparent().script().into();
            want_t.push((script.0 .0.clone(), p.amount));
        }
    }
    if t_out != want_t {
        return Err(WalletError::Internal(
            "transparent outputs differ from the plan".into(),
        ));
    }
    if !t_out.is_empty() {
        let expiry = u32::from(tx.expiry_height());
        if crate::params::CoinPolicy::new(coin, network).shielded_only_height().is_some_and(|a| expiry >= a) {
            return Err(WalletError::ShieldedOnly(
                "transparent outputs after the shielded-only activation".into(),
            ));
        }
    }

    // Expected shielded outputs, (receiver bytes, value), per pool.
    type Outs = Vec<([u8; 43], u64)>;
    let mut want_z: Outs = vec![];
    // Outputs of the Orchard-family (Orchard or Ironwood) land in the Ironwood bundle
    // where that pool is active (from Nu6.3): the same branch-driven rule `build` uses.
    let to_ironwood = crate::params::CoinPolicy::new(coin, network).ironwood_at(target);
    let (mut want_o, mut want_iw): (Outs, Outs) = (vec![], vec![]);
    let own_z = keys.change_address().to_bytes();
    let own_o = okeys.change_address().to_raw_address_bytes();
    let mut push_own = |v: u64| match plan.own_pool {
        Pool::Sapling => want_z.push((own_z, v)),
        Pool::Orchard | Pool::Ironwood => {
            if to_ironwood {
                want_iw.push((own_o, v))
            } else {
                want_o.push((own_o, v))
            }
        }
    };
    if plan.recipient.is_none() {
        push_own(plan.amount);
    }
    if plan.change > 0 {
        push_own(plan.change);
    }
    for p in plan.payments() {
        match &p.recipient {
            Recipient::Sapling { address, .. } => want_z.push((
                crate::sapling::decode_address(coin, network, address)
                    .ok_or_else(|| WalletError::InvalidAddress(address.clone()))?
                    .to_bytes(),
                p.amount,
            )),
            Recipient::Orchard { address, .. } => {
                let o = (orchard_receiver(coin, network, address)?.to_raw_address_bytes(), p.amount);
                if to_ironwood {
                    want_iw.push(o)
                } else {
                    want_o.push(o)
                }
            }
            Recipient::Transparent(_) => {}
        }
    }

    // Sapling: every output recovered at most once; zero-valued ones are padding.
    let mut got_z = vec![];
    if let Some(b) = tx.sapling_bundle() {
        let ovks = [keys.ovk(Scope::External), keys.ovk(Scope::Internal)];
        for o in b.shielded_outputs() {
            let r = ovks.iter().find_map(|k| {
                sapling::note_encryption::try_sapling_output_recovery(
                    k,
                    o,
                    sapling::note_encryption::Zip212Enforcement::On,
                )
            });
            if let Some((n, a, _)) = r {
                if n.value().inner() > 0 {
                    got_z.push((a.to_bytes(), n.value().inner()));
                }
            }
        }
        let nfs: Vec<String> = b
            .shielded_spends()
            .iter()
            .map(|sp| hex::encode(sp.nullifier().0))
            .collect();
        if !plan.notes.iter().all(|k| nfs.contains(&k.nullifier))
            || b.shielded_spends().len() < plan.notes.len()
        {
            return Err(WalletError::Internal(
                "Sapling spends differ from the plan".into(),
            ));
        }
    } else if !plan.notes.is_empty() {
        return Err(WalletError::Internal(
            "Sapling spends differ from the plan".into(),
        ));
    }
    // Orchard: the same, per action.
    let mut got_o = vec![];
    if tx.orchard_bundle().is_some() && !crate::params::CoinPolicy::new(coin, network).orchard_at(target) {
        return Err(WalletError::Internal("an Orchard bundle before NU1".into()));
    }
    let ovks = [
        okeys.ovk(orchard::keys::Scope::External),
        okeys.ovk(orchard::keys::Scope::Internal),
    ];
    match tx.orchard_bundle() {
        Some(b) => {
            if plan.orchard_notes.is_empty() && want_o.is_empty() {
                return Err(WalletError::Internal("unexpected Orchard bundle".into()));
            }
            for (a, v, _) in crate::orchard_pool::recover_outputs(b, &ovks)
                .into_iter()
                .flatten()
            {
                if v > 0 {
                    got_o.push((a.to_raw_address_bytes(), v));
                }
            }
            let nfs: Vec<String> = b
                .actions()
                .iter()
                .map(|a| hex::encode(a.nullifier().to_bytes()))
                .collect();
            if !plan
                .orchard_notes
                .iter()
                .all(|k| nfs.contains(&k.nullifier))
            {
                return Err(WalletError::Internal(
                    "Orchard spends differ from the plan".into(),
                ));
            }
            if *b.anchor() == orchard::Anchor::empty_tree() && !plan.orchard_notes.is_empty() {
                return Err(WalletError::Internal(
                    "Orchard spends with an empty anchor".into(),
                ));
            }
        }
        None if !plan.orchard_notes.is_empty() || !want_o.is_empty() => {
            return Err(WalletError::Internal(
                "the Orchard bundle is missing".into(),
            ));
        }
        None => {}
    }
    // Ironwood (ZIP 258): its own bundle, actions and anchor. From Nu6.3 the
    // Orchard-family outputs (change, a shield's amount, Orchard recipients) land
    // here instead of in the Orchard bundle (`to_ironwood`), and Ironwood notes
    // (`plan.ironwood_notes`) are spent here.
    let mut got_iw = vec![];
    match tx.ironwood_bundle() {
        Some(b) => {
            if !to_ironwood {
                return Err(WalletError::Internal(
                    "an Ironwood bundle before Nu6.3".into(),
                ));
            }
            if plan.ironwood_notes.is_empty() && want_iw.is_empty() {
                return Err(WalletError::Internal("unexpected Ironwood bundle".into()));
            }
            for (a, v, _) in crate::orchard_pool::recover_outputs(b, &ovks)
                .into_iter()
                .flatten()
            {
                if v > 0 {
                    got_iw.push((a.to_raw_address_bytes(), v));
                }
            }
            let nfs: Vec<String> = b
                .actions()
                .iter()
                .map(|a| hex::encode(a.nullifier().to_bytes()))
                .collect();
            if !plan
                .ironwood_notes
                .iter()
                .all(|k| nfs.contains(&k.nullifier))
            {
                return Err(WalletError::Internal(
                    "Ironwood spends differ from the plan".into(),
                ));
            }
            if *b.anchor() == orchard::Anchor::empty_tree() && !plan.ironwood_notes.is_empty() {
                return Err(WalletError::Internal(
                    "Ironwood spends with an empty anchor".into(),
                ));
            }
        }
        None if !plan.ironwood_notes.is_empty() || !want_iw.is_empty() => {
            return Err(WalletError::Internal(
                "the Ironwood bundle is missing".into(),
            ));
        }
        None => {}
    }
    for (mut w, mut g, pool) in [
        (want_z, got_z, "Sapling"),
        (want_o, got_o, "Orchard"),
        (want_iw, got_iw, "Ironwood"),
    ] {
        w.sort();
        g.sort();
        if w != g {
            return Err(WalletError::Internal(format!(
                "{pool} outputs differ from the plan"
            )));
        }
    }
    // Value balance: fee = transparent in - transparent out + Sapling, Orchard and
    // Ironwood value balances.
    let sapling_vb: i64 = tx
        .sapling_bundle()
        .map(|b| i64::from(*b.value_balance()))
        .unwrap_or(0);
    let orchard_vb: i64 = tx
        .orchard_bundle()
        .map(|b| i64::from(*b.value_balance()))
        .unwrap_or(0);
    let ironwood_vb: i64 = tx
        .ironwood_bundle()
        .map(|b| i64::from(*b.value_balance()))
        .unwrap_or(0);
    let t_in_sum: u64 = plan.t_inputs.iter().map(|c| c.value).sum();
    let t_out_sum: u64 = t_out.iter().map(|x| x.1).sum();
    let fee = t_in_sum as i64 - t_out_sum as i64 + sapling_vb + orchard_vb + ironwood_vb;
    if fee != plan.fee as i64 || plan.fee > FEE_CAP {
        return Err(WalletError::Internal(format!(
            "fee after build is {fee}, plan says {}",
            plan.fee
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::{
        branch_id_for, TESTNET_NU2_HEIGHT, ZECNERO_NU1_BRANCH_ID, ZECNERO_NU2_BRANCH_ID,
    };

    /// Zecnero's expiry for a transaction built for `target` (the CoinPolicy method).
    fn zmr_expiry(net: Network, target: u32, transparent: bool) -> Option<u32> {
        crate::params::CoinPolicy::new(crate::params::ZcashCoin::Zecnero, net)
            .expiry_for(target, transparent)
    }

    /// A shield of one transparent coin into `pool`, with the fee of its shape.
    fn shield_plan(net: Network, target: u32, pool: Pool, coin: &Coin) -> ShieldedPlan {
        let shape = Shape {
            t_inputs: 1,
            sapling_outputs: usize::from(pool == Pool::Sapling),
            orchard_outputs: usize::from(pool == Pool::Orchard),
            ..Default::default()
        };
        let fee = zip317_fee(crate::params::ZcashCoin::Zecnero, net, target, &shape).unwrap();
        ShieldedPlan {
            t_inputs: vec![coin.clone()],
            notes: vec![],
            orchard_notes: vec![],
            ironwood_notes: vec![],
            recipient: None,
            amount: coin.value - fee,
            more: vec![],
            change: 0,
            fee,
            own_pool: pool,
        }
    }

    /// A shield (t->z) built for the block before Testnet NU2, for NU2's first block and for
    /// Mainnet blocks: v5 every time (zcash_primitives' default for NU2's `Nu6_3` is v6, which
    /// zecnerod refuses), signed for the branch of the target block, expiring before NU2 when
    /// built before it. Into Sapling only where the network allows Sapling (before Testnet
    /// NU2): from NU2, and on Mainnet, a Sapling shield is refused before anything is built,
    /// and so is a Sapling shield before NU2 whose expiry reaches NU2.
    #[test]
    fn shield_is_v5_on_both_sides_of_nu2() {
        let Ok(prover) = crate::sapling::load_prover() else {
            eprintln!("Sapling parameters missing: shield build not exercised");
            return;
        };
        let nu2 = TESTNET_NU2_HEIGHT;
        let mainnet = u32::from(branch_id_for(crate::params::ZcashCoin::Zecnero, Network::Mainnet, 1));
        let cases = [
            (Network::Testnet, nu2 - 1, ZECNERO_NU1_BRANCH_ID, nu2 - 1),
            (
                Network::Testnet,
                nu2,
                ZECNERO_NU2_BRANCH_ID,
                nu2 + crate::params::EXPIRY_DELTA,
            ),
            (
                Network::Mainnet,
                1,
                mainnet,
                1 + crate::params::EXPIRY_DELTA,
            ),
            (
                Network::Mainnet,
                100_000,
                mainnet,
                100_000 + crate::params::EXPIRY_DELTA,
            ),
        ];
        for (net, target, branch, want_expiry) in cases {
            for pool in [Pool::Sapling, Pool::Orchard] {
                let sk = SecretKey::from_byte_array([9; 32]).unwrap();
                let keys = SaplingKeys::from_seed(crate::params::ZcashCoin::Zecnero, net, &[4; 64]);
                let okeys = crate::orchard_pool::OrchardKeys::from_seed(
                    crate::params::ZcashCoin::Zecnero,
                    net,
                    &[4; 64],
                )
                .unwrap();
                let coin = Coin {
                    txid: "11".repeat(32),
                    vout: 0,
                    value: 100_000_000,
                    address: crate::keys::address_of(crate::params::ZcashCoin::Zecnero, net, &sk),
                    height: 1,
                };
                let plan = shield_plan(net, target, pool, &coin);
                let expiry = zmr_expiry(net, target, false).unwrap();
                assert_eq!(expiry, want_expiry, "{net} {target}");
                let key_for = |a: &str| (a == coin.address).then_some(sk);
                let sapling_allowed = net.sapling_allowed_at(target);
                let built = build(
                    crate::params::ZcashCoin::Zecnero,
                    net,
                    target,
                    expiry,
                    sapling_allowed,
                    &plan,
                    &[],
                    sapling::Anchor::empty_tree(),
                    &[],
                    orchard::Anchor::empty_tree(),
                    &[],
                    None,
                    &keys,
                    &okeys,
                    &key_for,
                    Some(&prover),
                );
                if pool == Pool::Sapling && !sapling_allowed {
                    assert!(
                        matches!(built, Err(WalletError::OrchardOnly(_))),
                        "{net} {target}"
                    );
                    continue;
                }
                let built = built.unwrap();
                // The size estimate is an upper bound, and a close one.
                let shape = Shape {
                    t_inputs: 1,
                    sapling_outputs: usize::from(pool == Pool::Sapling),
                    orchard_outputs: usize::from(pool == Pool::Orchard),
                    ..Default::default()
                };
                let (len, est) = (
                    built.raw.len() as u64,
                    estimated_size(crate::params::ZcashCoin::Zecnero, net, target, &shape).unwrap(),
                );
                assert!(
                    len <= est && est < len + 1024,
                    "{net} {target}: {len} bytes, estimated {est}"
                );
                let tx =
                    Transaction::read(&built.raw[..], crate::params::branch_id_for(crate::params::ZcashCoin::Zecnero, net, target))
                        .unwrap();
                assert_eq!(
                    tx.version(),
                    zcash_primitives::transaction::TxVersion::V5,
                    "{net} {target}"
                );
                assert_eq!(
                    u32::from(tx.consensus_branch_id()),
                    branch,
                    "{net} {target}"
                );
                assert_eq!(tx.consensus_branch_id(), branch_id_for(crate::params::ZcashCoin::Zecnero, net, target));
                assert_eq!(
                    tx.orchard_bundle().is_some(),
                    pool == Pool::Orchard,
                    "{net} {target} {pool:?}"
                );
                assert_eq!(
                    tx.sapling_bundle().is_some(),
                    pool == Pool::Sapling,
                    "{net} {target} {pool:?}"
                );
                assert_eq!(built.expiry_height, want_expiry);
            }
        }
        // Before NU2 a Sapling shield whose expiry reaches NU2 is refused, even when the
        // network allows Sapling at its target.
        let net = Network::Testnet;
        let sk = SecretKey::from_byte_array([9; 32]).unwrap();
        let coin = Coin {
            txid: "11".repeat(32),
            vout: 0,
            value: 100_000_000,
            address: crate::keys::address_of(crate::params::ZcashCoin::Zecnero, net, &sk),
            height: 1,
        };
        let target = nu2 - 10;
        let key_for = |a: &str| (a == coin.address).then_some(sk);
        let built = build(
            crate::params::ZcashCoin::Zecnero,
            net,
            target,
            nu2,
            true,
            &shield_plan(net, target, Pool::Sapling, &coin),
            &[],
            sapling::Anchor::empty_tree(),
            &[],
            orchard::Anchor::empty_tree(),
            &[],
            None,
            &SaplingKeys::from_seed(crate::params::ZcashCoin::Zecnero, net, &[4; 64]),
            &crate::orchard_pool::OrchardKeys::from_seed(crate::params::ZcashCoin::Zecnero, net, &[4; 64]).unwrap(),
            &key_for,
            Some(&prover),
        );
        assert!(
            matches!(built, Err(WalletError::OrchardOnly(_))),
            "{:?}",
            built.err()
        );
    }

    /// Orchard and transparent payments, every payment on Mainnet, build without the Sapling
    /// prover, so they need no Sapling parameters (a wallet without them downloads 51 MB from
    /// the Zecnero mirror): an Orchard shield on Mainnet and on the Testnet before NU2, where
    /// Sapling is still allowed. A Sapling shield without the prover is refused, not built.
    #[test]
    fn orchard_builds_need_no_sapling_prover() {
        let nu2 = TESTNET_NU2_HEIGHT;
        let cases = [
            (Network::Mainnet, 1, Pool::Orchard),
            (Network::Testnet, nu2 - 1, Pool::Orchard),
            (Network::Testnet, nu2 - 1, Pool::Sapling),
        ];
        for (net, target, pool) in cases {
            let sk = SecretKey::from_byte_array([9; 32]).unwrap();
            let coin = Coin {
                txid: "11".repeat(32),
                vout: 0,
                value: 100_000_000,
                address: crate::keys::address_of(crate::params::ZcashCoin::Zecnero, net, &sk),
                height: 1,
            };
            let key_for = |a: &str| (a == coin.address).then_some(sk);
            let built = build(
                crate::params::ZcashCoin::Zecnero,
                net,
                target,
                zmr_expiry(net, target, false).unwrap(),
                net.sapling_allowed_at(target),
                &shield_plan(net, target, pool, &coin),
                &[],
                sapling::Anchor::empty_tree(),
                &[],
                orchard::Anchor::empty_tree(),
                &[],
                None,
                &SaplingKeys::from_seed(crate::params::ZcashCoin::Zecnero, net, &[4; 64]),
                &crate::orchard_pool::OrchardKeys::from_seed(
                    crate::params::ZcashCoin::Zecnero,
                    net,
                    &[4; 64],
                )
                .unwrap(),
                &key_for,
                None,
            );
            if pool == Pool::Sapling {
                assert!(
                    matches!(built, Err(WalletError::Internal(ref m)) if m.contains("Sapling parameters")),
                    "{net} {target}: {:?}",
                    built.err()
                );
                continue;
            }
            let tx = Transaction::read(
                &built.unwrap().raw[..],
                crate::params::branch_id_for(crate::params::ZcashCoin::Zecnero, net, target),
            )
            .unwrap();
            assert!(
                tx.sapling_bundle().is_none() && tx.orchard_bundle().is_some(),
                "{net} {target}"
            );
        }
    }

    /// Orchard spends are what make a transaction large: about 3.2 KB each with their share of
    /// the proof. The largest move or send the wallet makes (150 notes) stays far below
    /// zecnerod's largest transaction, 2,000,000 bytes.
    #[test]
    fn size_estimate_per_note() {
        let (net, nu2) = (Network::Testnet, TESTNET_NU2_HEIGHT);
        let orchard = |n| {
            estimated_size(
                crate::params::ZcashCoin::Zecnero,
                net,
                nu2,
                &Shape {
                    orchard_spends: n,
                    orchard_outputs: 1,
                    ..Default::default()
                },
            )
            .unwrap()
        };
        assert_eq!(orchard(11) - orchard(10), 884 + 2_272);
        // Padding: a bundle has at least two actions.
        assert_eq!(orchard(0), orchard(1));
        assert_eq!(orchard(1), orchard(2));
        let most = orchard(crate::tx::MAX_INPUTS);
        assert!(most > 450_000 && most < 500_000, "{most}");
        assert!(most < MAX_TX_BYTES);
        let sapling = estimated_size(
            crate::params::ZcashCoin::Zecnero,
            net,
            nu2 - 1,
            &Shape {
                sapling_spends: crate::tx::MAX_INPUTS,
                orchard_outputs: 1,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(sapling > 50_000 && sapling < 70_000, "{sapling}");
    }
}

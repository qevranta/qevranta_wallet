//! Compact-block records and the trial decryption the gRPC scan needs.
//!
//! A lightwalletd indexer serves `CompactBlock`s: the block's identity, its transactions'
//! txids, and for every shielded output only what trial decryption needs (the commitment,
//! the ephemeral key and the first 52 bytes of the ciphertext, ZIP 307). This module holds
//! those records and the decryption helpers; the scan's accounting for them is in
//! [`crate::sapling::Scanning::compact_block`], which reuses the same trees, note records
//! and witnesses as the full-node path.
//!
//! Pool tags matter: `actions` is the Orchard pool and `ironwoodActions` the Ironwood pool
//! (NU6.3). A chain may use either, both, or (Zecnero) only `actions`; the pool comes from
//! which list an action is in, never from the chain.
//!
//! A compact block does not carry a transaction's shielded **value balances** (32-byte
//! commitments) nor the outputs' **out ciphertexts**, so a compact-scanned transaction's
//! fee and its payments to third parties are unknown; [`crate::sapling::TxInfo::compact`]
//! records that instead of writing zeros that would read as "no shielded value".

use orchard::keys::{FullViewingKey as OrchardFvk, IncomingViewingKey as OrchardIvk};
use orchard::note::ExtractedNoteCommitment as OrchardCmx;
use orchard::note_encryption::{IronwoodDomain, NoteEncryptionDomain, OrchardDomain};
use orchard::note_encryption::CompactAction as OrchardCompactAction;
use orchard::{Address as OrchardAddress, Note as OrchardNote};
use sapling::keys::PreparedIncomingViewingKey;
use sapling::note::ExtractedNoteCommitment;
use sapling::note_encryption::CompactOutputDescription;
use sapling::{Note as SaplingNote, PaymentAddress};
use zcash_note_encryption::{try_compact_note_decryption, EphemeralKeyBytes};
use zip32::Scope;

/// One transaction of a compact block, as the indexer serves it.
#[derive(Clone, Debug, Default)]
pub struct CompactTx {
    /// Index within the block; 0 is the coinbase.
    pub index: u64,
    /// The txid in protocol order (as served), not byte-reversed.
    pub txid: [u8; 32],
    /// The indexer's fee if it could compute one (0 = unreported; the wallet does not use
    /// it for display, see the module note).
    pub fee: u32,
    /// Sapling spend nullifiers.
    pub spends: Vec<[u8; 32]>,
    /// Sapling outputs (the compact encoding).
    pub outputs: Vec<CompactOutput>,
    /// Orchard pool actions.
    pub actions: Vec<CompactAction>,
    /// Ironwood pool actions (NU6.3). Same encoding as Orchard's.
    pub ironwood_actions: Vec<CompactAction>,
    pub pq_vin: Vec<PqOutPoint>,
    pub pq_vout: Vec<PqOutput>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PqOutPoint {
    /// Protocol order, not display order.
    pub txid: [u8; 32],
    pub index: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PqOutput {
    pub value: u64,
    pub format: u8,
    pub scheme: u8,
    pub commitment: [u8; 32],
    /// Shared transparent output index (legacy outputs precede PQ outputs).
    pub index: u32,
}

/// A Sapling output, reduced to what a light client needs.
#[derive(Clone, Debug)]
pub struct CompactOutput {
    pub cmu: [u8; 32],
    pub ephemeral_key: [u8; 32],
    /// The first 52 bytes of the enc ciphertext.
    pub ciphertext: [u8; 52],
}

/// An Orchard or Ironwood action, reduced to what a light client needs.
#[derive(Clone, Debug)]
pub struct CompactAction {
    pub nullifier: [u8; 32],
    pub cmx: [u8; 32],
    pub ephemeral_key: [u8; 32],
    /// The first 52 bytes of the enc ciphertext.
    pub ciphertext: [u8; 52],
}

impl CompactTx {
    /// The txid as the wallet records it: display order, hex.
    pub fn txid_hex(&self) -> String {
        let mut h = self.txid;
        h.reverse();
        hex::encode(h)
    }
}

/// The note commitment trees' sizes after a block, from the indexer's `chainMetadata`.
/// A pool the chain or server omits reads as 0, which is what "no such tree" means here.
#[derive(Clone, Copy, Debug, Default)]
pub struct TreeSizes {
    pub sapling: u32,
    pub orchard: u32,
    pub ironwood: u32,
}

/// A compact block, as the indexer serves it.
#[derive(Clone, Debug, Default)]
pub struct CompactBlock {
    pub height: u32,
    /// Block id in protocol order (as served).
    pub hash: [u8; 32],
    pub prev_hash: [u8; 32],
    /// The header's timestamp.
    pub time: u32,
    pub vtx: Vec<CompactTx>,
    pub sizes: TreeSizes,
}

impl CompactBlock {
    /// The block id as the wallet records it: display order, hex.
    pub fn hash_hex(&self) -> String {
        let mut h = self.hash;
        h.reverse();
        hex::encode(h)
    }
}

/// Trial-decrypts one Sapling output with the wallet's incoming viewing keys.
pub fn sapling_output(
    ivks: &[(Scope, PreparedIncomingViewingKey)],
    cmu: &[u8; 32],
    ephemeral_key: &[u8; 32],
    ciphertext: &[u8; 52],
) -> Option<(SaplingNote, PaymentAddress, Scope)> {
    let cmu = Option::from(ExtractedNoteCommitment::from_bytes(cmu))?;
    let output = CompactOutputDescription {
        ephemeral_key: EphemeralKeyBytes(*ephemeral_key),
        cmu,
        enc_ciphertext: *ciphertext,
    };
    for (scope, ivk) in ivks {
        if let Some((note, addr)) =
            sapling::note_encryption::try_sapling_compact_note_decryption(
                ivk,
                &output,
                sapling::note_encryption::Zip212Enforcement::On,
            )
        {
            return Some((note, addr, *scope));
        }
    }
    None
}

/// Trial-decrypts an Orchard-encoded action: the Orchard pool with [`OrchardDomain`], the
/// Ironwood pool (NU6.3) with [`IronwoodDomain`] — same keys, same encryption, different
/// accepted note-plaintext version.
///
/// Returns the note, its address and the scope it was found under.
pub fn orchard_action(
    fvk: &OrchardFvk,
    action: &CompactAction,
    ironwood: bool,
) -> Option<(OrchardNote, OrchardAddress, Scope)> {
    let cmx = Option::<OrchardCmx>::from(OrchardCmx::from_bytes(&action.cmx))?;
    let nf = Option::from(orchard::note::Nullifier::from_bytes(&action.nullifier))?;
    let ca = OrchardCompactAction::from_parts(
        nf,
        cmx,
        EphemeralKeyBytes(action.ephemeral_key),
        action.ciphertext,
    );
    let keys: [(Scope, OrchardIvk); 2] = [
        (Scope::External, fvk.to_ivk(Scope::External)),
        (Scope::Internal, fvk.to_ivk(Scope::Internal)),
    ];
    for (scope, ivk) in keys {
        let found = if ironwood {
            let d: IronwoodDomain = NoteEncryptionDomain::for_compact_action(&ca);
            try_compact_note_decryption(&d, &ivk.prepare(), &ca)
        } else {
            let d: OrchardDomain = NoteEncryptionDomain::for_compact_action(&ca);
            try_compact_note_decryption(&d, &ivk.prepare(), &ca)
        };
        if let Some((note, addr)) = found {
            // The note must commit to exactly this action's cmx, or its witness is wrong.
            if OrchardCmx::from(note.commitment()).to_bytes() == action.cmx {
                return Some((note, addr, scope));
            }
        }
    }
    None
}

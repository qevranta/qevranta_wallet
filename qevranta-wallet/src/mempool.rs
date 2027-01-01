//! Payments that are still in the mempool.
//!
//! The indexer's `GetMempoolStream` serves unmined transactions as their raw consensus bytes.
//! [`pending_incoming`] trial-decrypts them with the wallet's own viewing keys, so Home can
//! say "incoming, unconfirmed" before the payment is mined.
//!
//! Nothing here is saved. A mempool transaction can be replaced or never mined, so these
//! notes never enter the scan's state, the balance or the history: the figures that money is
//! counted by (and the exchange's `minconf`) keep counting only mined notes.

use orchard::keys::IncomingViewingKey as OrchardIvk;
use sha2::{Digest, Sha256};
use zcash_primitives::transaction::Transaction;
use zcash_protocol::consensus::BranchId;

use crate::error::{Result, WalletError};
use crate::params::{Network, ZcashCoin};
use crate::shield::Pool;
use crate::viewkey::ViewingKeys;

/// One unmined transaction's payment to this wallet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingIncoming {
    /// The transaction's id, as it will be recorded once mined.
    pub txid: String,
    pub pool: Pool,
    /// The note's value, in zats.
    pub value: u64,
    /// The address that was paid, as this wallet encodes addresses; `None` when it cannot be
    /// written in an address of this coin (or is the wallet's own change).
    pub address: Option<String>,
    /// The text memo, when the sender put one there.
    pub memo: Option<String>,
}

/// What one unmined transaction pays this wallet.
///
/// `raw` is an untrusted transaction from the indexer: one that does not parse is an error
/// the caller skips, never something shown as a payment. An unmined transaction carries no
/// height, so `branch` is the branch id of the chain it is for, taken at the indexer's tip
/// ([`crate::params::branch_id_for`]).
pub fn pending_incoming(
    keys: &ViewingKeys,
    coin: ZcashCoin,
    network: Network,
    branch: BranchId,
    raw: &[u8],
) -> Result<Vec<PendingIncoming>> {
    let tx = Transaction::read(raw, branch)
        .map_err(|e| WalletError::Internal(format!("mempool transaction: {e}")))?;
    let txid = tx.txid().to_string();
    let mut out = vec![];

    if let Some(bundle) = tx.sapling_bundle() {
        let ivks = keys.sapling_ivks();
        for output in bundle.shielded_outputs() {
            for (scope, ivk) in &ivks {
                let Some((note, addr, memo)) = sapling::note_encryption::try_sapling_note_decryption(
                    ivk,
                    output,
                    sapling::note_encryption::Zip212Enforcement::On,
                ) else {
                    continue;
                };
                out.push(PendingIncoming {
                    txid: txid.clone(),
                    pool: Pool::Sapling,
                    value: note.value().inner(),
                    // A change output pays the wallet's own internal address, which is not a
                    // receiving address: it is reported by pool and value only.
                    address: (*scope == zip32::Scope::External)
                        .then(|| crate::sapling::encode_address(coin, network, &addr)),
                    memo: crate::sapling::memo_text(&hex::encode(memo)),
                });
                break;
            }
        }
    }

    // `actions` is the Orchard pool. The Ironwood pool (NU6.3) is the same keys under
    // another domain, and only the ZEC chain has one: Zecnero has no Ironwood pool, so a
    // bundle there is never looked for.
    if let Some(bundle) = tx.orchard_bundle() {
        decrypt_orchard_family(
            &mut out,
            &txid,
            Pool::Orchard,
            bundle,
            keys,
            coin,
            network,
        );
    }
    if coin == ZcashCoin::Zcash {
        if let Some(bundle) = tx.ironwood_bundle() {
            decrypt_orchard_family(
                &mut out,
                &txid,
                Pool::Ironwood,
                bundle,
                keys,
                coin,
                network,
            );
        }
    }

    Ok(out)
}

/// Trial-decrypt one Orchard-family bundle (Orchard or Ironwood: same keys and encryption,
/// different pool tag) and append what it pays this wallet.
fn decrypt_orchard_family<A: orchard::bundle::Authorization, V>(
    out: &mut Vec<PendingIncoming>,
    txid: &str,
    pool: Pool,
    bundle: &orchard::Bundle<A, V>,
    keys: &ViewingKeys,
    coin: ZcashCoin,
    network: Network,
) {
    let ivks: Vec<OrchardIvk> = keys.orchard_ivks().into_iter().map(|(_, k)| k).collect();
    if ivks.is_empty() {
        return;
    }
    for (_, _, note, addr, memo) in bundle.decrypt_outputs_with_keys(&ivks) {
        let address = crate::orchard_pool::encode_unified(coin, network, &addr, None, None)
            .ok()
            .filter(|a| !a.is_empty());
        out.push(PendingIncoming {
            txid: txid.to_string(),
            pool,
            value: note.value().inner(),
            address,
            memo: crate::sapling::memo_text(&hex::encode(memo)),
        });
    }
}

/// [`pending_incoming`] over several raw transactions, skipping the ones that do not parse.
/// The input is capped by the caller: it comes from the indexer.
pub fn pending_incoming_all(
    keys: &ViewingKeys,
    coin: ZcashCoin,
    network: Network,
    branch: BranchId,
    raw_txs: &[Vec<u8>],
) -> Vec<PendingIncoming> {
    let mut all = vec![];
    for raw in raw_txs {
        if let Ok(mut ours) = pending_incoming(keys, coin, network, branch, raw) {
            all.append(&mut ours);
        }
    }
    all
}

/// The id of an unmined transaction as this wallet would record it once mined: the txid in
/// display order (byte-reversed), the same form the scan's records use. `None` for bytes that
/// are not a transaction.
pub fn mempool_txid(raw: &[u8], branch: BranchId) -> Option<String> {
    let tx = Transaction::read(raw, branch).ok()?;
    Some(tx.txid().to_string())
}

/// A digest of the mempool transactions, so a caller can tell whether anything changed since
/// the last look without keeping the transactions themselves.
pub fn mempool_digest(raw_txs: &[Vec<u8>]) -> String {
    let mut h = Sha256::new();
    for raw in raw_txs {
        h.update(Sha256::digest(raw));
    }
    hex::encode(&h.finalize()[..8])
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::viewkey::SaplingView;
    use sapling::zip32::ExtendedSpendingKey;

    fn keys() -> ViewingKeys {
        let xsk = ExtendedSpendingKey::master(&[7u8; 32]).expect("a fixed seed is a valid key");
        ViewingKeys {
            sapling: Some(SaplingView::Full(xsk.to_diversifiable_full_viewing_key())),
            orchard: None,
            pq_receivers: None,
        }
    }

    #[test]
    fn malformed_transactions_are_refused_and_skipped() {
        let keys = keys();
        let zmr = BranchId::ZmrGenesis;
        assert!(pending_incoming(&keys, ZcashCoin::Zecnero, Network::Regtest, zmr, &[]).is_err());
        assert!(pending_incoming(&keys, ZcashCoin::Zecnero, Network::Regtest, zmr, &[0xff; 8]).is_err());
        // Over a list, the bad ones are skipped and the rest is still read.
        assert!(pending_incoming_all(
            &keys,
            ZcashCoin::Zecnero,
            Network::Regtest,
            zmr,
            &[vec![0xff; 8], vec![]]
        )
        .is_empty());
        assert_eq!(mempool_txid(&[0xff; 8], zmr), None);
    }

    #[test]
    fn the_digest_follows_the_transactions_not_their_order() {
        let a = vec![1u8, 2, 3];
        let b = vec![4u8, 5, 6];
        assert_eq!(mempool_digest(&[a.clone(), b.clone()]), mempool_digest(&[a, b]));
        assert_ne!(mempool_digest(&[vec![1u8, 2, 3]]), mempool_digest(&[vec![4u8, 5, 6]]));
    }

    /// A decryptable Orchard output for a throwaway key, wrapped in a v6 transaction.
    ///
    /// The key is derived from a fixed seed and is never a wallet's. The proof is zero bytes
    /// of the canonical length for one action: the transaction parses and the note decrypts,
    /// but the bundle does not verify, which is all the mempool reader needs.
    fn orchard_fixture(value: u64) -> (ViewingKeys, Vec<u8>, String) {
        use orchard::bundle::{Authorized, Bundle, BundleVersion, Flags};
        use orchard::keys::{FullViewingKey, Scope, SpendingKey};
        use orchard::note::{Note, NoteVersion, Rho, RandomSeed, TransmittedNoteCiphertext};
        use orchard::note_encryption::{OrchardDomain, OrchardNoteEncryption};
        use orchard::primitives::redpallas;
        use orchard::value::NoteValue;
        use orchard::{Anchor, Proof};
        use pasta_curves::pallas;
        use zcash_note_encryption::Domain;

        let sk = SpendingKey::from_bytes([0x5a; 32]).unwrap();
        let fvk = FullViewingKey::from(&sk);
        let recipient = fvk.address_at(0u32, Scope::External);

        // The decrypting side takes rho from the action's nullifier: `Action::rho` is the
        // nullifier's inner field element, i.e. its bytes. So the fixture's nullifier is the
        // chosen rho, otherwise the commitment check fails and nothing decrypts.
        let rho = Rho::from_bytes(&[0x12; 32]).unwrap();
        let nf = orchard::note::Nullifier::from_bytes(&rho.to_bytes()).unwrap();
        let note = Note::from_parts(
            recipient,
            NoteValue::from_raw(value),
            rho,
            RandomSeed::from_bytes([0x22; 32], &rho).unwrap(),
            NoteVersion::V2,
        )
        .unwrap();
        let encryptor = OrchardNoteEncryption::new(None, note.clone(), [0u8; 512]);
        let ciphertext = TransmittedNoteCiphertext {
            epk_bytes: OrchardDomain::epk_bytes(encryptor.epk()).0,
            enc_ciphertext: encryptor.encrypt_note_plaintext(),
            out_ciphertext: [0u8; 80],
        };

        // A spend authorizing key from the same seed gives rk (a valid, non-identity point).
        let ask = orchard::keys::SpendAuthorizingKey::from(&sk);
        let rk: redpallas::VerificationKey<redpallas::SpendAuth> =
            orchard::keys::SpendValidatingKey::from(&ask).randomize(&pallas::Scalar::from(1u64));
        let cmx = orchard::note::ExtractedNoteCommitment::from(note.commitment());
        let cv_net = orchard::value::ValueCommitment::from_bytes(&[0u8; 32]).unwrap();
        let sig: redpallas::Signature<redpallas::SpendAuth> = redpallas::Signature::from([0u8; 64]);
        let action = orchard::Action::from_parts(nf, rk, cmx, ciphertext, cv_net, sig).unwrap();
        let actions = nonempty::NonEmpty::new(action);

        // Under V3 the Orchard pool cannot carry the cross-address bit, so the unrestricted
        // flag set is not encodable: spends and outputs on, bit 2 clear.
        let flags = Flags::from_byte(0b11, BundleVersion::orchard_v3()).unwrap();
        let bundle: Bundle<Authorized, _> = Bundle::try_from_parts(
            actions,
            flags,
            zcash_protocol::value::ZatBalance::from_i64(0).unwrap(),
            Anchor::empty_tree(),
            Authorized::from_parts(
                Proof::new(vec![0u8; Proof::expected_proof_size(1)]),
                redpallas::Signature::<redpallas::Binding>::from([0u8; 64]),
            ),
            BundleVersion::orchard_v3(),
        )
        .unwrap();

        let tx: zcash_primitives::transaction::TransactionData<zcash_primitives::transaction::Authorized> =
            zcash_primitives::transaction::TransactionData::from_parts_v6(
            BranchId::Nu6_3,
            0,
            zcash_protocol::consensus::BlockHeight::from_u32(0),
            None,
            None,
            Some(bundle),
            None,
        );
        let tx = tx
            .map_authorization(
                (),
                (),
                (), // identity maps for the empty transparent/Sapling bundles
            )
            .freeze()
            .unwrap();
        let txid = tx.txid().to_string();
        let mut raw = vec![];
        tx.write(&mut raw).unwrap();

        let keys = ViewingKeys {
            sapling: None,
            orchard: Some(crate::viewkey::OrchardView::Full(fvk)),
            pq_receivers: None,
        };
        (keys, raw, txid)
    }

    #[test]
    fn an_orchard_output_in_the_mempool_decrypts_to_its_value() {
        let (keys, raw, txid) = orchard_fixture(123_456);
        let found = pending_incoming(
            &keys,
            ZcashCoin::Zcash,
            Network::Mainnet,
            BranchId::Nu6_3,
            &raw,
        )
        .expect("the fixture is a valid transaction");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].txid, txid);
        assert_eq!(found[0].pool, Pool::Orchard);
        assert_eq!(found[0].value, 123_456);
        assert!(found[0].address.is_some(), "the recipient address is reported");
    }

    #[test]
    fn a_transaction_for_someone_else_pays_nothing() {
        use orchard::keys::SpendingKey;

        let (_, raw, _) = orchard_fixture(123_456);
        let other = SpendingKey::from_bytes([0x77; 32]).unwrap();
        let other_fvk = orchard::keys::FullViewingKey::from(&other);
        let keys = ViewingKeys {
            sapling: None,
            orchard: Some(crate::viewkey::OrchardView::Full(other_fvk)),
            pq_receivers: None,
        };
        let found = pending_incoming(
            &keys,
            ZcashCoin::Zcash,
            Network::Mainnet,
            BranchId::Nu6_3,
            &raw,
        )
        .expect("the fixture is a valid transaction");
        assert!(found.is_empty());
    }
}

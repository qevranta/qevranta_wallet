//! Experimental, single-key ZIP 333 spends. Legacy selection and fees are separate.

use std::convert::Infallible;

use zcash_keys::keys::transparent::pq::SeedPqSigner;
use zcash_primitives::transaction::{
    builder::{BuildConfig, Builder, BundlePadding},
    fees::{transparent::{InputSize, OutputView}, zip317::FeeRule as Zip317, FeeRule},
    sighash::{V7SighashData, V7SignatureContext},
    Transaction, TxVersion,
};
use zcash_protocol::{consensus::BranchId, value::Zatoshis};
use zcash_transparent::{
    address::TransparentAddress,
    builder::{PqInputInfo, TransparentSigningSet},
    bundle::{pq::{self, bonsai::PublicKey, verification::BonsaiSignatureChecker}, OutPoint, TxOut},
    sighash::TransparentSigningContext,
};

use crate::{
    error::{Result, WalletError},
    params::{pq_active, Network, ZcashCoin, ZcashParams},
    sapling::PqCoin,
    shield::NoSaplingProver,
};

use super::{sum_zat, Signed, DUST, FEE_CAP};

pub(crate) struct Plan {
    pub inputs: Vec<PqCoin>,
    pub amount: u64,
    pub fee: u64,
    pub change: u64,
}

pub(crate) fn prev_txid(coin: &PqCoin) -> String {
    zcash_protocol::TxId::from_bytes(coin.outpoint.txid).to_string()
}

pub(crate) fn lock_key(coin: &PqCoin) -> String {
    format!("pq:{}:{}", prev_txid(coin), coin.outpoint.index)
}

fn internal(e: impl std::fmt::Debug) -> WalletError {
    WalletError::Internal(format!("PQ transaction: {e:?}"))
}

fn zats(value: u64) -> Result<Zatoshis> {
    Zatoshis::from_u64(value).map_err(internal)
}

pub(crate) fn check_branch(coin: ZcashCoin, network: Network, target: u32, expiry: u32) -> Result<()> {
    if network != Network::Testnet || !pq_active(coin, network, target)
        || !pq_active(coin, network, expiry) || target > expiry
    {
        return Err(WalletError::Refused("experimental PQ spending requires Zcash testnet at NU8".into()));
    }
    Ok(())
}

fn builder(target: u32, expiry: u32) -> Result<Builder<ZcashParams, ()>> {
    check_branch(ZcashCoin::Zcash, Network::Testnet, target, expiry)?;
    let mut b = Builder::new(
        ZcashParams::new(ZcashCoin::Zcash, Network::Testnet),
        target.into(),
        BuildConfig::Standard {
            sapling_anchor: None,
            orchard_anchor: None,
            ironwood_anchor: None,
            orchard_padding: BundlePadding::DEFAULT,
            ironwood_padding: BundlePadding::DEFAULT,
        },
    ).with_expiry_height(expiry.into());
    b.propose_version::<Infallible>(TxVersion::V7).map_err(internal)?;
    Ok(b)
}

fn input(coin: &PqCoin, public_key: &PublicKey) -> Result<PqInputInfo<Zatoshis>> {
    let body = public_key.single_key_body().to_vec();
    let commitment = pq::Commitment::from_body(&body);
    let output = pq::Output::new(zats(coin.value)?, pq::Scheme::BONSAI, commitment);
    PqInputInfo::from_parts(
        OutPoint::new(coin.outpoint.txid, coin.outpoint.index),
        output,
        zcash_script::script::Code(body),
    ).map_err(internal)
}

pub(crate) fn select(
    mut coins: Vec<PqCoin>,
    public_key: &PublicKey,
    dest: &TransparentAddress,
    change_dest: &TransparentAddress,
    amount: u64,
    target: u32,
    expiry: u32,
    limit: usize,
) -> Result<Plan> {
    zats(amount)?;
    if amount < DUST {
        return Err(WalletError::AmountBelowDust { amount, dust: DUST });
    }
    coins.sort_by_key(|c| (std::cmp::Reverse(c.value), c.outpoint.txid, c.outpoint.index));
    let spendable = sum_zat(coins.iter().map(|c| c.value))?;
    let fee_rule = Zip317::standard();
    let mut exact = builder(target, expiry)?;
    exact.add_transparent_output(dest, zats(amount)?).map_err(internal)?;
    let mut with_change = builder(target, expiry)?;
    with_change.add_transparent_output(dest, zats(amount)?).map_err(internal)?;
    with_change.add_transparent_output(change_dest, zats(DUST)?).map_err(internal)?;
    let mut picked = vec![];
    let mut total = 0;
    let mut needed = amount;
    let truncated = coins.len() > limit;
    for coin in coins.into_iter().take(limit) {
        let record = input(&coin, public_key)?;
        exact.add_transparent_pq_input(record.clone());
        with_change.add_transparent_pq_input(record);
        picked.push(coin.clone());
        total += coin.value;
        let fee = exact.get_fee(&fee_rule).map_err(internal)?.into_u64();
        let change_fee = with_change.get_fee(&fee_rule).map_err(internal)?.into_u64();
        let (fee, change) = if total == amount + fee {
            (fee, 0)
        } else if total >= amount + change_fee + DUST {
            (change_fee, total - amount - change_fee)
        } else {
            needed = amount + fee;
            continue;
        };
        if fee > FEE_CAP {
            return Err(WalletError::FeeCapExceeded { fee, cap: FEE_CAP });
        }
        return Ok(Plan { inputs: picked, amount, fee, change });
    }
    if truncated {
        return Err(WalletError::TooManyInputs { max: limit });
    }
    if total > needed {
        return Err(WalletError::Refused("the remaining PQ value cannot pay for non-dust change; adjust the amount".into()));
    }
    Err(WalletError::InsufficientFunds { needed, spendable })
}

/// Authenticate the full-node answer by txid, shared output index, amount, and
/// commitment before using it as spent-output context. Never spend PQ coinbase.
pub(crate) fn check_prevout(coin: &PqCoin, public_key: &PublicKey, raw: &[u8]) -> Result<()> {
    let record = input(coin, public_key)?;
    let mut bytes = raw;
    let tx = Transaction::read(&mut bytes, BranchId::Nu8).map_err(internal)?;
    let bundle = tx.transparent_bundle().ok_or_else(|| internal("missing previous bundle"))?;
    if !bytes.is_empty() || tx.txid().as_ref() != &coin.outpoint.txid
        || tx.version() != TxVersion::V7 || tx.consensus_branch_id() != BranchId::Nu8
        || tx.coinbase_bundle().is_some()
        || coin.outpoint.index.checked_sub(bundle.vout().len() as u32)
            .and_then(|i| bundle.pq_outputs().get(i as usize)) != Some(record.coin())
    {
        return Err(WalletError::Refused("PQ previous output does not match the scanned coin and seed, or is coinbase".into()));
    }
    Ok(())
}

pub(crate) fn sign(
    plan: &Plan,
    signer: &SeedPqSigner,
    public_key: &PublicKey,
    dest: &TransparentAddress,
    change_dest: Option<TransparentAddress>,
    target: u32,
    expiry: u32,
) -> Result<Signed> {
    let mut b = builder(target, expiry)?;
    let mut prevouts = vec![];
    let mut expected = vec![TxOut::new(zats(plan.amount)?, dest.script().into())];
    b.add_transparent_output(dest, zats(plan.amount)?).map_err(internal)?;
    if plan.change > 0 {
        let dest = change_dest.ok_or_else(|| internal("missing change address"))?;
        expected.push(TxOut::new(zats(plan.change)?, dest.script().into()));
        b.add_transparent_output(&dest, zats(plan.change)?).map_err(internal)?;
    }
    for coin in &plan.inputs {
        let record = input(coin, public_key)?;
        let outpoint = OutPoint::new(coin.outpoint.txid, coin.outpoint.index);
        if prevouts.iter().any(|(p, _)| p == &outpoint) {
            return Err(internal("duplicate PQ input"));
        }
        prevouts.push((outpoint, record.coin().clone()));
        b.add_transparent_pq_input(record);
    }
    let fee_rule = Zip317::standard();
    if plan.inputs.is_empty() || plan.fee > FEE_CAP
        || sum_zat(plan.inputs.iter().map(|c| c.value))? != sum_zat([plan.amount, plan.fee, plan.change])?
        || b.get_fee(&fee_rule).map_err(internal)?.into_u64() != plan.fee
    {
        return Err(internal("PQ plan no longer balances at its quoted fee"));
    }
    let result = b.build(
        &TransparentSigningSet::new(), signer, &[], &[],
        getrandom::rand_core::UnwrapErr(getrandom::SysRng),
        &NoSaplingProver, &NoSaplingProver, &fee_rule,
    ).map_err(internal)?;
    let mut raw = vec![];
    result.transaction().write(&mut raw)?;
    let tx = Transaction::read(raw.as_slice(), BranchId::Nu8).map_err(internal)?;
    tx.check_v7_consensus_rules().map_err(internal)?;
    let bundle = tx.transparent_bundle().ok_or_else(|| internal("missing signed bundle"))?;
    let fee = fee_rule.fee_required(
        &ZcashParams::new(ZcashCoin::Zcash, Network::Testnet), target.into(),
        bundle.pq_inputs().iter().map(InputSize::from),
        bundle.vout().iter().map(OutputView::serialized_size), 0, 0, 0, 0,
    ).map_err(internal)?;
    if tx.consensus_branch_id() != BranchId::Nu8 || u32::from(tx.expiry_height()) != expiry
        || tx.sapling_bundle().is_some() || tx.orchard_bundle().is_some() || tx.ironwood_bundle().is_some()
        || !bundle.vin().is_empty() || !bundle.pq_outputs().is_empty()
        || bundle.vout() != expected || bundle.pq_inputs().len() != prevouts.len()
        || fee.into_u64() != plan.fee || tx.fee_amount() != Some(fee)
    {
        return Err(internal("signed PQ transaction differs from preview"));
    }
    let context = TransparentSigningContext::new(vec![], prevouts.clone());
    let sighashes = V7SighashData::from_transaction(&tx, &(), &context).map_err(internal)?;
    for (index, (signed, (outpoint, coin))) in bundle.pq_inputs().iter().zip(prevouts).enumerate() {
        if signed.prevout() != &outpoint {
            return Err(internal("signed PQ outpoint differs from preview"));
        }
        let digest = sighashes.signature_hash(&V7SignatureContext::Pq { index }).map_err(internal)?;
        coin.verify_spend(signed.script_sig(), &BonsaiSignatureChecker::new(
            *digest.as_ref(), tx.lock_time(), signed.sequence(),
        )).map_err(internal)?;
    }
    Ok(Signed { raw, txid: tx.txid().to_string() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use zcash_protocol::consensus::{NetworkUpgrade, Parameters};
    use zcash_transparent::builder::NoPqKeys;

    fn activation() -> u32 {
        ZcashParams::new(ZcashCoin::Zcash, Network::Testnet)
            .activation_height(NetworkUpgrade::Nu8).unwrap().into()
    }

    #[test]
    fn refuses_wrong_coin_network_and_branch() {
        let h = activation();
        assert!(check_branch(ZcashCoin::Zcash, Network::Testnet, h, h + 40).is_ok());
        assert!(check_branch(ZcashCoin::Zcash, Network::Testnet, h - 1, h).is_err());
        assert!(check_branch(ZcashCoin::Zcash, Network::Testnet, h, h - 1).is_err());
        assert!(check_branch(ZcashCoin::Zecnero, Network::Testnet, h, h).is_err());
        assert!(check_branch(ZcashCoin::Zcash, Network::Mainnet, h, h).is_err());
    }

    #[test]
    fn restored_seed_spends_mixed_index_fixture_with_verified_fee() {
        use crate::{compact::PqOutPoint, viewkey::ViewingKeys};
        const SEED: [u8; 64] = [17; 64]; // Synthetic; never used on a network.
        let (_, receive_key) = ViewingKeys::seed_pq_signer(Network::Testnet, &SEED).unwrap();
        let h = activation();
        let expiry = h + 40;
        let mut funding = builder(h, expiry).unwrap();
        let value = 1_000_000;
        let out = pq::Output::new(zats(value).unwrap(), pq::Scheme::BONSAI,
            pq::Commitment::from_body(&receive_key.single_key_body()));
        funding.add_transparent_pq_output(out);
        let mut legacy = TransparentSigningSet::new();
        let pk = legacy.add_key(secp256k1::SecretKey::from_secret_bytes([3; 32]).unwrap());
        let dest = TransparentAddress::from_pubkey(&pk);
        funding.add_transparent_output(&dest, zats(1_000).unwrap()).unwrap();
        let fee_rule = Zip317::standard();
        let fee = funding.get_fee(&fee_rule).unwrap().into_u64();
        funding.add_transparent_p2pkh_input(pk, OutPoint::new([4; 32], 0),
            TxOut::new(zats(value + 1_000 + fee).unwrap(), dest.script().into())).unwrap();
        let funding = funding.build(&legacy, &NoPqKeys, &[], &[],
            getrandom::rand_core::UnwrapErr(getrandom::SysRng),
            &NoSaplingProver, &NoSaplingProver, &fee_rule).unwrap();
        let funding = funding.transaction();
        let mut raw = vec![];
        funding.write(&mut raw).unwrap();
        let coin = PqCoin { outpoint: PqOutPoint { txid: *funding.txid().as_ref(), index: 1 }, value };
        let (signer, key) = ViewingKeys::seed_pq_signer(Network::Testnet, &SEED).unwrap();
        assert_eq!(key, receive_key);
        check_prevout(&coin, &key, &raw).unwrap();
        let mut wrong = coin.clone();
        wrong.outpoint.index = 0;
        assert!(check_prevout(&wrong, &key, &raw).is_err());
        wrong = coin.clone();
        wrong.value += 1;
        assert!(check_prevout(&wrong, &key, &raw).is_err());
        let change_dest = TransparentAddress::PublicKeyHash([8; 20]);
        let mut plan = select(vec![coin.clone()], &key, &dest, &change_dest, 123_456, h, expiry, 1).unwrap();
        assert_eq!(plan.fee, 10_000); // NU8: ten logical actions at 1,000 zats each.
        assert_eq!(plan.change, value - plan.amount - plan.fee);
        sign(&plan, &signer, &key, &dest, Some(change_dest), h, expiry).unwrap();
        plan.fee += 1;
        assert!(sign(&plan, &signer, &key, &dest, Some(change_dest), h, expiry).is_err());

        let exact_amount = value - 10_000;
        let select_one = |amount| select(vec![coin.clone()], &key, &dest, &change_dest, amount, h, expiry, 1);
        let exact = select_one(exact_amount).unwrap();
        assert_eq!((exact.fee, exact.change), (10_000, 0));
        sign(&exact, &signer, &key, &dest, None, h, expiry).unwrap();
        assert!(select_one(exact_amount - DUST + 1).is_err());
        assert_eq!(select_one(exact_amount - DUST).unwrap().change, DUST);

        let mut second = coin.clone();
        second.outpoint.txid = [5; 32]; // Synthetic distinct input for fee and cap checks.
        let select_two = |limit| select(vec![coin.clone(), second.clone()], &key, &dest, &change_dest, value, h, expiry, limit);
        assert!(matches!(select_two(1), Err(WalletError::TooManyInputs { max: 1 })));
        let two = select_two(2).unwrap();
        assert_eq!((two.inputs.len(), two.fee, two.change), (2, 20_000, value - 20_000));
        sign(&two, &signer, &key, &dest, Some(change_dest), h, expiry).unwrap();
    }
}

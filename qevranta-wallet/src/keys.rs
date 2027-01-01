//! Seed phrases, BIP-44 transparent key derivation, WIF import and address encoding.

use ripemd::Ripemd160;
use secp256k1::{PublicKey, SecretKey};
use sha2::{Digest, Sha256};
use zcash_protocol::consensus::NetworkConstants;
use zcash_keys::keys::transparent::{AccountPrivKey, NonHardenedChildIndex, TransparentKeyScope};
use zeroize::{Zeroize, Zeroizing};

use crate::error::{Result, WalletError};
use crate::params::{Network, ZcashCoin, ZcashParams};

/// A BIP-39 seed phrase. Zeroized on drop.
pub struct SeedPhrase(Zeroizing<String>);

impl SeedPhrase {
    pub fn generate() -> SeedPhrase {
        let m = bip0039::Mnemonic::<bip0039::English>::generate(bip0039::Count::Words24);
        SeedPhrase(Zeroizing::new(m.phrase().to_string()))
    }

    /// Parses and normalizes (lowercase, single spaces). Checks word list and checksum.
    pub fn parse(words: &str) -> Result<SeedPhrase> {
        // One buffer, lowercased character by character: no intermediate String or Vec
        // holds a word, so no copy of the seed is left unzeroized.
        let mut norm = Zeroizing::new(String::with_capacity(words.len()));
        let mut n = 0usize;
        for w in words.split_whitespace() {
            if n > 0 {
                norm.push(' ');
            }
            for c in w.chars() {
                norm.extend(c.to_lowercase());
            }
            n += 1;
        }
        if ![12, 15, 18, 21, 24].contains(&n) {
            return Err(WalletError::InvalidSeedPhrase(format!(
                "expected 24 words (or 12/15/18/21), got {n}"
            )));
        }
        bip0039::Mnemonic::<bip0039::English>::validate(norm.as_str())
            .map_err(|e| WalletError::InvalidSeedPhrase(e.to_string()))?;
        Ok(SeedPhrase(norm))
    }

    pub fn phrase(&self) -> &str {
        &self.0
    }

    /// The words, zeroized when the returned value is dropped.
    pub fn words(&self) -> Zeroizing<Vec<String>> {
        Zeroizing::new(self.0.split(' ').map(str::to_string).collect())
    }

    /// The 64-byte BIP-39 seed (empty BIP-39 passphrase).
    pub fn to_seed(&self) -> Zeroizing<[u8; 64]> {
        let m = bip0039::Mnemonic::<bip0039::English>::from_phrase(self.0.as_str())
            .expect("validated at construction");
        Zeroizing::new(m.to_seed(""))
    }
}

impl std::fmt::Debug for SeedPhrase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SeedPhrase(<redacted>)")
    }
}

/// External (receive) or internal (change) BIP-44 chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Chain {
    External = 0,
    Internal = 1,
}

/// Derives the secret key at `m/44'/coin'/0'/chain/index`.
pub fn derive_secret(
    coin: ZcashCoin,
    network: Network,
    seed: &[u8],
    chain: Chain,
    index: u32,
) -> Result<SecretKey> {
    // m/44'/coin'/0' with the coin's own type (Zecnero 8733, Zcash 133 on
    // Mainnet), not the vendored constant.
    use bip32::{ChildNumber, ExtendedPrivateKey};
    let e = |x: bip32::Error| WalletError::Internal(format!("bip32: {x}"));
    let xprv = ExtendedPrivateKey::<secp256k1::SecretKey>::new(seed)
        .map_err(e)?
        .derive_child(ChildNumber::new(44, true).map_err(e)?)
        .map_err(e)?
        .derive_child(
            ChildNumber::new(ZcashParams::new(coin, network).coin_type(), true).map_err(e)?,
        )
        .map_err(e)?
        .derive_child(ChildNumber::new(0, true).map_err(e)?)
        .map_err(e)?;
    let acct = AccountPrivKey::from_extended_privkey(xprv);
    let idx = NonHardenedChildIndex::from_index(index)
        .ok_or_else(|| WalletError::Internal("address index out of range".into()))?;
    let scope = match chain {
        Chain::External => TransparentKeyScope::EXTERNAL,
        Chain::Internal => TransparentKeyScope::INTERNAL,
    };
    acct.derive_secret_key(scope, idx)
        .map_err(|e| WalletError::Internal(format!("bip32: {e}")))
}

pub fn derivation_path(coin: ZcashCoin, network: Network, chain: Chain, index: u32) -> String {
    format!(
        "m/44'/{}'/0'/{}/{}",
        ZcashParams::new(coin, network).coin_type(),
        chain as u32,
        index
    )
}

pub fn pubkey_of(sk: &SecretKey) -> PublicKey {
    PublicKey::from_secret_key(sk)
}

/// HASH160 of the compressed public key.
pub fn hash160(pk: &PublicKey) -> [u8; 20] {
    Ripemd160::digest(Sha256::digest(pk.serialize())).into()
}

/// Base58Check P2PKH address for `network` and `coin`.
pub fn encode_p2pkh(coin: ZcashCoin, network: Network, hash: &[u8; 20]) -> String {
    let mut v = ZcashParams::new(coin, network).b58_pubkey_address_prefix().to_vec();
    v.extend_from_slice(hash);
    bs58::encode(v).with_check().into_string()
}

pub fn address_of(coin: ZcashCoin, network: Network, sk: &SecretKey) -> String {
    encode_p2pkh(coin, network, &hash160(&pubkey_of(sk)))
}

/// A parsed transparent destination.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Destination {
    P2pkh([u8; 20]),
    P2sh([u8; 20]),
}

impl Destination {
    pub fn to_transparent(&self) -> zcash_transparent::address::TransparentAddress {
        use zcash_transparent::address::TransparentAddress;
        match self {
            Destination::P2pkh(h) => TransparentAddress::PublicKeyHash(*h),
            Destination::P2sh(h) => TransparentAddress::ScriptHash(*h),
        }
    }
}

/// Parses a destination address. Only transparent addresses of `network` for `coin`
/// are accepted; shielded/unified/TEX addresses get `ShieldedNotSupported`.
pub fn parse_destination(coin: ZcashCoin, network: Network, addr: &str) -> Result<Destination> {
    let addr = addr.trim();
    let p = ZcashParams::new(coin, network);
    if let Ok(bytes) = bs58::decode(addr).with_check(None).into_vec() {
        if bytes.len() == 22 {
            let prefix = [bytes[0], bytes[1]];
            let mut hash = [0u8; 20];
            hash.copy_from_slice(&bytes[2..]);
            if prefix == p.b58_pubkey_address_prefix() {
                return Ok(Destination::P2pkh(hash));
            }
            if prefix == p.b58_script_address_prefix() {
                return Ok(Destination::P2sh(hash));
            }
            // Another network's transparent prefixes, for this coin.
            for other in [Network::Mainnet, Network::Testnet, Network::Regtest] {
                if other == network {
                    continue;
                }
                let q = ZcashParams::new(coin, other);
                if prefix == q.b58_pubkey_address_prefix()
                    || prefix == q.b58_script_address_prefix()
                {
                    return Err(WalletError::WrongNetwork {
                        expected: network,
                        found: other.to_string(),
                    });
                }
            }
        }
        return Err(WalletError::InvalidAddress(
            if coin == ZcashCoin::Zecnero {
                format!("{addr} is not a Zecnero {network} transparent address (Zcash t-addresses are not valid here)")
            } else {
                format!("{addr} is not a Zcash {network} transparent address")
            },
        ));
    }
    // A shielded shape under this coin's HRPs: sapling payment addresses
    // (ns1 / ntestsapling1 / nregtestsapling1 for ZMR; zs1 / ztestsapling1 for ZEC)
    // and unified addresses (nu1 / nutest1 / nuregtest1; u1 / utest1...). This
    // function resolves transparent destinations only, so any shielded shape is
    // refused as such.
    let lower_addr = addr.to_ascii_lowercase();
    for other in [Network::Mainnet, Network::Testnet, Network::Regtest] {
        let q = ZcashParams::new(coin, other);
        if lower_addr.starts_with(q.hrp_sapling_payment_address())
            || lower_addr.starts_with(q.hrp_unified_address())
        {
            return Err(WalletError::ShieldedNotSupported(addr.to_string()));
        }
    }
    if zcash_address::ZcashAddress::try_from_encoded(addr).is_ok() {
        return Err(WalletError::ShieldedNotSupported(addr.to_string()));
    }
    Err(WalletError::InvalidAddress(addr.to_string()))
}

/// Decodes a WIF key (network secret-key prefix, 32 bytes, `0x01` compressed flag,
/// Base58Check).
pub fn parse_wif(coin: ZcashCoin, network: Network, wif: &str) -> Result<SecretKey> {
    let mut bytes = Zeroizing::new(
        bs58::decode(wif.trim())
            .with_check(None)
            .into_vec()
            .map_err(|_| WalletError::InvalidKey("not a Base58Check WIF key".into()))?,
    );
    let res = (|| {
        if bytes.len() == 33 {
            return Err(WalletError::InvalidKey(
                "uncompressed WIF keys are not supported (zecnero-keygen emits compressed keys)"
                    .into(),
            ));
        }
        if bytes.len() != 34 || bytes[33] != 0x01 {
            return Err(WalletError::InvalidKey(
                "unexpected WIF length/format".into(),
            ));
        }
        let want = ZcashParams::new(coin, network).b58_secret_key_prefix();
        if bytes[0] != want[0] {
            let found = match bytes[0] {
                0x80 => "Mainnet",
                0xEF => "Testnet",
                _ => "an unknown network",
            };
            return Err(WalletError::WrongNetwork {
                expected: network,
                found: found.into(),
            });
        }
        let mut secret_bytes = Zeroizing::new([0u8; 32]);
        secret_bytes.copy_from_slice(&bytes[1..33]);
        SecretKey::from_secret_bytes(*secret_bytes)
            .map_err(|_| WalletError::InvalidKey("secret out of range".into()))
    })();
    bytes.zeroize();
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::ZcashCoin::{Zecnero as ZMR, Zcash as ZEC};

    // Vectors from zecnerod zebra-utils/src/lib.rs `keygen_test_vectors` (public test secrets).
    #[test]
    fn keygen_wif_vectors() {
        let sk = parse_wif(
            ZMR,
            Network::Testnet,
            "cMahea7zqjxrtgAbB7LSGbcQUr1uX1ojuat9jZodMN87JcbXMTcA",
        )
        .unwrap();
        assert_eq!(
            address_of(ZMR, Network::Testnet, &sk),
            "nmH2sBPxwa1KyUGqPf37WMsk9ZQrWM7uZ67"
        );
        let sk = parse_wif(
            ZMR,
            Network::Regtest,
            "cMahea7zqjxrtgAbB7LSGbcQUr1uX1ojuat9jZoforEvMaELZnkp",
        )
        .unwrap();
        assert_eq!(
            address_of(ZMR, Network::Regtest, &sk),
            "nmFjRjhupgdgVhG9GW8USBQyWhoJ84tLMND"
        );
        assert!(matches!(
            parse_wif(
                ZMR,
                Network::Testnet,
                "KwDiBf89QgGbjEhKnhXJuH7LrciVrZi3qYjgd9M7rFU73sVHnoWn"
            ),
            Err(WalletError::WrongNetwork { .. })
        ));
    }

    #[test]
    fn destinations() {
        let n = Network::Testnet;
        assert!(matches!(
            parse_destination(ZMR, n, "nmH2sBPxwa1KyUGqPf37WMsk9ZQrWM7uZ67"),
            Ok(Destination::P2pkh(_))
        ));
        assert!(matches!(
            parse_destination(ZMR, n, "N1Bm72r9hZ9WvgLEDJiM3gPKNH4Ku4n3BGR"),
            Err(WalletError::WrongNetwork { .. })
        ));
        // Zcash testnet t-address is not a Zecnero address.
        assert!(matches!(
            parse_destination(ZMR, n, "tmEZhbWHTpdKMw5it8YDspUXSMGQyFwovpU"),
            Err(WalletError::InvalidAddress(_))
        ));
        assert!(matches!(
            parse_destination(ZMR, n, "garbage"),
            Err(WalletError::InvalidAddress(_))
        ));
    }

    #[test]
    fn bip44_derivation_path_and_determinism() {
        // BIP-39 test mnemonic (public, all-"abandon" vector).
        let p = SeedPhrase::parse("abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about").unwrap();
        let seed = p.to_seed();
        let a = derive_secret(ZMR, Network::Testnet, &seed[..], Chain::External, 0).unwrap();
        let b = derive_secret(ZMR, Network::Testnet, &seed[..], Chain::External, 0).unwrap();
        let c = derive_secret(ZMR, Network::Testnet, &seed[..], Chain::Internal, 0).unwrap();
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(address_of(ZMR, Network::Testnet, &a).starts_with("nm"));
        assert_eq!(
            derivation_path(ZMR, Network::Testnet, Chain::Internal, 7),
            "m/44'/1'/0'/1/7"
        );
        // Independent anchor: the widely published Bitcoin testnet BIP-44 vector for this
        // mnemonic at m/44'/1'/0'/0/0 is mkpZhYtJu2r87Js3pDiWJDmPte2NRZ8bJV. Same path, same
        // key, so the same HASH160 under Zecnero's "nm" prefix.
        let btc = bs58::decode("mkpZhYtJu2r87Js3pDiWJDmPte2NRZ8bJV")
            .with_check(None)
            .into_vec()
            .unwrap();
        assert_eq!(&btc[1..], &hash160(&pubkey_of(&a))[..]);
    }

    /// Mainnet coin type 8733 (confirmed 2026-09-24). The expected address was computed by an
    /// independent pure-Python BIP-39/32/44 implementation (secp256k1, HMAC-SHA512,
    /// SHA-256, RIPEMD-160), which also reproduces the published Bitcoin testnet vector
    /// mkpZhYtJu2r87Js3pDiWJDmPte2NRZ8bJV for coin type 1.
    #[test]
    fn mainnet_coin_type_8733_vector() {
        let p = SeedPhrase::parse("abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about").unwrap();
        let seed = p.to_seed();
        assert_eq!(Network::Mainnet.coin_type(), 8733);
        assert_eq!(bip32::ChildNumber::new(8733, true).unwrap().0, 0x8000_221D);
        assert_eq!(
            derivation_path(ZMR, Network::Mainnet, Chain::External, 0),
            "m/44'/8733'/0'/0/0"
        );
        let m = derive_secret(ZMR, Network::Mainnet, &seed[..], Chain::External, 0).unwrap();
        assert_eq!(
            address_of(ZMR, Network::Mainnet, &m),
            "N172JtzDXQpTWVg36MwgwznTcBEB5TRnAc1"
        );
        // Testnet unchanged: coin type 1.
        assert_eq!(Network::Testnet.coin_type(), 1);
        assert_eq!(
            derivation_path(ZMR, Network::Testnet, Chain::External, 0),
            "m/44'/1'/0'/0/0"
        );
        let t = derive_secret(ZMR, Network::Testnet, &seed[..], Chain::External, 0).unwrap();
        assert_eq!(
            address_of(ZMR, Network::Testnet, &t),
            "nmBfD2jsfHwt5fA2qXukK1KtETwqcqeLxLS"
        );
        assert_ne!(hash160(&pubkey_of(&m)), hash160(&pubkey_of(&t)));
        // Mainnet destinations: N1 accepted, Testnet refused as WrongNetwork, and vice versa.
        assert!(parse_destination(ZMR, Network::Mainnet, "N172JtzDXQpTWVg36MwgwznTcBEB5TRnAc1").is_ok());
        assert!(matches!(
            parse_destination(ZMR, Network::Mainnet, "nmBfD2jsfHwt5fA2qXukK1KtETwqcqeLxLS"),
            Err(WalletError::WrongNetwork { .. })
        ));
        assert!(matches!(
            parse_destination(ZMR, Network::Testnet, "N172JtzDXQpTWVg36MwgwznTcBEB5TRnAc1"),
            Err(WalletError::WrongNetwork { .. })
        ));
        // WIF: keygen's Mainnet vector for secret 1.
        let k = parse_wif(
            ZMR,
            Network::Mainnet,
            "KwDiBf89QgGbjEhKnhXJuH7LrciVrZi3qYjgd9M7rFU73sVHnoWn",
        )
        .unwrap();
        assert_eq!(
            address_of(ZMR, Network::Mainnet, &k),
            "N1Bm72r9hZ9WvgLEDJiM3gPKNH4Ku4n3BGR"
        );
    }

    /// ZEC transparency: coin type 133 on Mainnet (1 on Testnet), Zcash t-address
    /// encodings, and Zecnero addresses refused for a ZEC wallet (and vice versa).
    #[test]
    fn zcash_transparent_keys_and_addresses() {
        let p = SeedPhrase::parse("abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about").unwrap();
        let seed = p.to_seed();
        assert_eq!(
            derivation_path(ZEC, Network::Mainnet, Chain::External, 0),
            "m/44'/133'/0'/0/0"
        );
        assert_eq!(
            derivation_path(ZEC, Network::Testnet, Chain::External, 0),
            "m/44'/1'/0'/0/0"
        );
        let m = derive_secret(ZEC, Network::Mainnet, &seed[..], Chain::External, 0).unwrap();
        let t = derive_secret(ZEC, Network::Testnet, &seed[..], Chain::External, 0).unwrap();
        // Same coin type (1) on Testnet: identical key material to the ZMR testnet key.
        let zmr_t = derive_secret(ZMR, Network::Testnet, &seed[..], Chain::External, 0).unwrap();
        assert_eq!(t, zmr_t);
        assert_ne!(m, t);
        // ZEC Mainnet transparent prefix is t1 (0x1cb8); the ZMR Mainnet address N1... is not
        // a ZEC address and a ZEC t1... is not a ZMR address.
        let a = address_of(ZEC, Network::Mainnet, &m);
        assert!(a.starts_with('t'), "{a}");
        assert!(parse_destination(ZEC, Network::Mainnet, &a).is_ok());
        assert!(matches!(
            parse_destination(ZEC, Network::Mainnet, "N172JtzDXQpTWVg36MwgwznTcBEB5TRnAc1"),
            Err(WalletError::InvalidAddress(_))
        ));
        assert!(matches!(
            parse_destination(ZMR, Network::Mainnet, &a),
            Err(WalletError::InvalidAddress(_))
        ));
        // ZEC Testnet t-address (prefix 0x1d25) is accepted on ZEC Testnet only.
        let ta = address_of(ZEC, Network::Testnet, &t);
        assert!(parse_destination(ZEC, Network::Testnet, &ta).is_ok());
        assert!(matches!(
            parse_destination(ZEC, Network::Mainnet, &ta),
            Err(WalletError::WrongNetwork { .. })
        ));
    }

    #[test]
    fn seed_phrase_validation() {
        assert!(SeedPhrase::parse("abandon abandon").is_err());
        let s = SeedPhrase::generate();
        assert_eq!(s.words().len(), 24);
        assert!(SeedPhrase::parse(&s.phrase().to_uppercase()).is_ok());
    }
}

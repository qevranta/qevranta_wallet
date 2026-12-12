//! Constants for the Zecnero test network.
//!
//! The address encodings of Zecnero specification section 5.11.

/// The testnet coin type for ZEC, as defined by [SLIP 44].
///
/// [SLIP 44]: https://github.com/satoshilabs/slips/blob/master/slip-0044.md
pub const COIN_TYPE: u32 = 1;

/// The HRP for a Bech32-encoded testnet Sapling [`ExtendedSpendingKey`].
///
/// Defined in [ZIP 32].
///
/// [`ExtendedSpendingKey`]: https://docs.rs/sapling-crypto/latest/sapling_crypto/zip32/struct.ExtendedSpendingKey.html
/// [ZIP 32]: https://github.com/zcash/zips/blob/main/zips/zip-0032.rst
// Zecnero: assigned by specification section 5.11; Zcash uses "secret-extended-key-test".
pub const HRP_SAPLING_EXTENDED_SPENDING_KEY: &str = "zmr-secret-extended-key-test";

/// The HRP for a Bech32-encoded testnet Sapling [`ExtendedFullViewingKey`].
///
/// Defined in [ZIP 32].
///
/// [`ExtendedFullViewingKey`]: https://docs.rs/sapling-crypto/latest/sapling_crypto/zip32/struct.ExtendedFullViewingKey.html
/// [ZIP 32]: https://github.com/zcash/zips/blob/main/zips/zip-0032.rst
// Zecnero: assigned by specification section 5.11; Zcash uses "zxviewtestsapling".
pub const HRP_SAPLING_EXTENDED_FULL_VIEWING_KEY: &str = "nxviewtestsapling";

/// The HRP for a Bech32-encoded testnet Sapling [`PaymentAddress`].
///
/// Defined in section 5.6.4 of the [Zcash Protocol Specification].
///
/// [`PaymentAddress`]: https://docs.rs/sapling-crypto/latest/sapling_crypto/struct.PaymentAddress.html
/// [Zcash Protocol Specification]: https://github.com/zcash/zips/blob/main/rendered/protocol/protocol.pdf
// Zecnero: assigned by specification section 5.11; Zcash uses "ztestsapling".
pub const HRP_SAPLING_PAYMENT_ADDRESS: &str = "ntestsapling";

/// The prefix for a Base58Check-encoded testnet Sprout address.
///
/// Defined in the [Zcash Protocol Specification section 5.6.3][sproutpaymentaddrencoding].
///
/// [sproutpaymentaddrencoding]: https://zips.z.cash/protocol/protocol.pdf#sproutpaymentaddrencoding
// Zecnero: Sprout is removed (specification section 7), so this prefix is never encoded or
// decoded. It is still Zecnero's own value rather than Zcash's, so that no encoding a Zecnero
// build can produce reads as a Zcash address. It encodes addresses leading with `nz`.
pub const B58_SPROUT_ADDRESS_PREFIX: [u8; 2] = [0x12, 0x0b];

/// The prefix for a Base58Check-encoded DER-encoded testnet [`SecretKey`], as specified via the
/// bitcoin-derived [`EncodeSecret`] format function.
///
/// [`SecretKey`]: https://docs.rs/secp256k1/latest/secp256k1/struct.SecretKey.html
/// [`EncodeSecret`]: https://github.com/zcash/zcash/blob/1f1f7a385adc048154e7f25a3a0de76f3658ca09/src/key_io.cpp#L298
pub const B58_SECRET_KEY_PREFIX: [u8; 1] = [0xef];

/// The prefix for a Base58Check-encoded testnet transparent [`PublicKeyHash`].
///
/// [`PublicKeyHash`]: https://docs.rs/zcash_primitives/latest/zcash_primitives/legacy/enum.TransparentAddress.html
// Zecnero: assigned by specification section 5.11, so that every address starts with "nm";
// Zcash uses [0x1d, 0x25], which starts with "tm".
pub const B58_PUBKEY_ADDRESS_PREFIX: [u8; 2] = [0x19, 0xc4];

/// The prefix for a Base58Check-encoded testnet transparent [`ScriptHash`].
///
/// [`ScriptHash`]: https://docs.rs/zcash_primitives/latest/zcash_primitives/legacy/enum.TransparentAddress.html
// Zecnero: assigned by specification section 5.11, so that every address starts with "n2";
// Zcash uses [0x1c, 0xba], which starts with "t2".
pub const B58_SCRIPT_ADDRESS_PREFIX: [u8; 2] = [0x19, 0x59];

/// The HRP for a Bech32m-encoded testnet [ZIP 320] TEX address.
///
/// [ZIP 320]: https://zips.z.cash/zip-0320
// Zecnero: TEX addresses are rejected; see the Mainnet constant of the same name.
pub const HRP_TEX_ADDRESS: &str = "ntextest";

/// The HRP for a Bech32m-encoded testnet Unified Address.
///
/// Defined in [ZIP 316][zip-0316].
///
/// [zip-0316]: https://zips.z.cash/zip-0316
// Zecnero: assigned by specification section 5.11; Zcash uses "utest".
pub const HRP_UNIFIED_ADDRESS: &str = "nutest";

/// The HRP for a Bech32m-encoded testnet Unified FVK.
///
/// Defined in [ZIP 316][zip-0316].
///
/// [zip-0316]: https://zips.z.cash/zip-0316
// Zecnero: assigned by specification section 5.11; Zcash uses "uviewtest".
pub const HRP_UNIFIED_FVK: &str = "nuviewtest";

/// The HRP for a Bech32m-encoded testnet Unified IVK.
///
/// Defined in [ZIP 316][zip-0316].
///
/// [zip-0316]: https://zips.z.cash/zip-0316
// Zecnero: assigned by specification section 5.11; Zcash uses "uivktest".
pub const HRP_UNIFIED_IVK: &str = "nuivktest";

//! Constants for the Zecnero main network.
//!
//! The address encodings of Zecnero specification section 5.11. Every value assigned there
//! differs from Zcash's, so a Zcash encoding is rejected by the decoders that read these
//! constants, and a Zecnero encoding is rejected by Zcash.

/// The mainnet coin type for ZMR, as defined by [SLIP 44].
///
/// [SLIP 44]: https://github.com/satoshilabs/slips/blob/master/slip-0044.md
// Zecnero: the SLIP-44 coin type for ZMR; Zcash uses 133. It is used only for key derivation paths.
pub const COIN_TYPE: u32 = 8733;

/// The HRP for a Bech32-encoded mainnet Sapling [`ExtendedSpendingKey`].
///
/// Defined in [ZIP 32].
///
/// [`ExtendedSpendingKey`]: https://docs.rs/sapling-crypto/latest/sapling_crypto/zip32/struct.ExtendedSpendingKey.html
/// [ZIP 32]: https://github.com/zcash/zips/blob/main/zips/zip-0032.rst
// Zecnero: assigned by specification section 5.11; Zcash uses "secret-extended-key-main".
pub const HRP_SAPLING_EXTENDED_SPENDING_KEY: &str = "zmr-secret-extended-key-main";

/// The HRP for a Bech32-encoded mainnet [`ExtendedFullViewingKey`].
///
/// Defined in [ZIP 32].
///
/// [`ExtendedFullViewingKey`]: https://docs.rs/sapling-crypto/latest/sapling_crypto/zip32/struct.ExtendedFullViewingKey.html
/// [ZIP 32]: https://github.com/zcash/zips/blob/main/zips/zip-0032.rst
// Zecnero: assigned by specification section 5.11; Zcash uses "zxviews".
pub const HRP_SAPLING_EXTENDED_FULL_VIEWING_KEY: &str = "nxviews";

/// The HRP for a Bech32-encoded mainnet Sapling [`PaymentAddress`].
///
/// Defined in section 5.6.4 of the [Zcash Protocol Specification].
///
/// [`PaymentAddress`]: https://docs.rs/sapling-crypto/latest/sapling_crypto/struct.PaymentAddress.html
/// [Zcash Protocol Specification]: https://github.com/zcash/zips/blob/main/rendered/protocol/protocol.pdf
// Zecnero: assigned by specification section 5.11; Zcash uses "zs".
pub const HRP_SAPLING_PAYMENT_ADDRESS: &str = "ns";

/// The prefix for a Base58Check-encoded mainnet Sprout address.
///
/// Defined in the [Zcash Protocol Specification section 5.6.3][sproutpaymentaddrencoding].
///
/// [sproutpaymentaddrencoding]: https://zips.z.cash/protocol/protocol.pdf#sproutpaymentaddrencoding
// Zecnero: Sprout is removed (specification section 7), so this prefix is never encoded or
// decoded. It is still Zecnero's own value rather than Zcash's, so that no encoding a Zecnero
// build can produce reads as a Zcash address. It encodes addresses leading with `NZ`.
pub const B58_SPROUT_ADDRESS_PREFIX: [u8; 2] = [0x08, 0x75];

/// The prefix for a Base58Check-encoded DER-encoded mainnet [`SecretKey`], as specified via the
/// bitcoin-derived [`EncodeSecret`] format function.
///
/// [`SecretKey`]: https://docs.rs/secp256k1/latest/secp256k1/struct.SecretKey.html
/// [`EncodeSecret`]: https://github.com/zcash/zcash/blob/1f1f7a385adc048154e7f25a3a0de76f3658ca09/src/key_io.cpp#L298
pub const B58_SECRET_KEY_PREFIX: [u8; 1] = [0x80];

/// The prefix for a Base58Check-encoded mainnet [`PublicKeyHash`].
///
/// [`PublicKeyHash`]: https://docs.rs/zcash_transparent/latest/zcash_transparent/address/enum.TransparentAddress.html
// Zecnero: assigned by specification section 5.11, so that every address starts with "N1";
// Zcash uses [0x1c, 0xb8], which starts with "t1".
pub const B58_PUBKEY_ADDRESS_PREFIX: [u8; 2] = [0x0b, 0xd3];

/// The prefix for a Base58Check-encoded mainnet [`ScriptHash`].
///
/// [`ScriptHash`]: https://docs.rs/zcash_transparent/latest/zcash_transparent/address/enum.TransparentAddress.html
// Zecnero: assigned by specification section 5.11, so that every address starts with "N3";
// Zcash uses [0x1c, 0xbd], which starts with "t3".
pub const B58_SCRIPT_ADDRESS_PREFIX: [u8; 2] = [0x0b, 0xd8];

/// The HRP for a Bech32m-encoded mainnet [ZIP 320] TEX address.
///
/// [ZIP 320]: https://zips.z.cash/zip-0320
// Zecnero: section 7 does not carry ZIP 320 over, so nothing encodes a TEX address today. The
// prefix is still Zecnero's rather than Zcash's, so that no encoding a Zecnero build can produce
// reads as a Zcash address. Its Base58Check counterpart is the P2PKH prefix; see
// `zebra_chain::parameters::NetworkKind::tex_address_prefix`.
pub const HRP_TEX_ADDRESS: &str = "ntex";

/// The HRP for a Bech32m-encoded mainnet Unified Address.
///
/// Defined in [ZIP 316][zip-0316].
///
/// [zip-0316]: https://zips.z.cash/zip-0316
// Zecnero: assigned by specification section 5.11; Zcash uses "u".
pub const HRP_UNIFIED_ADDRESS: &str = "nu";

/// The HRP for a Bech32m-encoded mainnet Unified FVK.
///
/// Defined in [ZIP 316][zip-0316].
///
/// [zip-0316]: https://zips.z.cash/zip-0316
// Zecnero: assigned by specification section 5.11; Zcash uses "uview".
pub const HRP_UNIFIED_FVK: &str = "nuview";

/// The HRP for a Bech32m-encoded mainnet Unified IVK.
///
/// Defined in [ZIP 316][zip-0316].
///
/// [zip-0316]: https://zips.z.cash/zip-0316
// Zecnero: assigned by specification section 5.11; Zcash uses "uivk".
pub const HRP_UNIFIED_IVK: &str = "nuivk";

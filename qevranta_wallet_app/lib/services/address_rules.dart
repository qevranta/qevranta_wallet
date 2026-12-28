/// Fast-fail recipient address checks per coin and network.
///
/// These are a HINT only: the wallet's own decode on preview is the authority.
/// Prefixes come from the coin's address-encoding constants:
///   ZMR (Zecnero): unified only -- 'nu' mainnet, 'nutest' testnet. Sapling and
///     transparent payments are refused by Zecnero consensus, so those prefixes
///     are refused here.
///   ZEC (Zcash): unified 'u' mainnet / 'utest' testnet, Sapling 'zs' mainnet /
///     'ztestsapling' testnet, transparent t1/t3 (mainnet) and tm/t2 (testnet),
///     and TEX 'tex'. Upstream consensus permits all of these, so none is
///     refused; only a non-unified-free check is applied for a malformed or
///     wrong-network confusable.
///
/// Returns a user-facing refusal, or null when the address may proceed.
String? refusedReasonForAddress(String address, {required String coin, required String network}) {
  final a = address.trim();
  if (a.isEmpty) return 'Enter a recipient address.';
  final lower = a.toLowerCase();
  final upper = a.toUpperCase();
  if (a != lower && a != upper) {
    return 'That address mixes uppercase and lowercase, which no valid '
        'address does. Copy it again.';
  }

  if (coin == 'zcash') {
    return _refusedReasonZec(lower, network);
  }
  return _refusedReasonZmr(lower, network);
}

/// Whether an address is a transparent (public) destination, as opposed to a
/// shielded one (unified or Sapling). Only meaningful for a coin that allows
/// transparent payments (ZEC); ZMR has no transparent recipients.
bool isTransparentDestination(String address, {required String coin}) {
  if (coin != 'zcash') return false;
  final lower = address.trim().toLowerCase();
  return lower.startsWith('t1') ||
      lower.startsWith('t3') ||
      lower.startsWith('tm') ||
      lower.startsWith('t2') ||
      lower.startsWith('tex');
}

String? _refusedReasonZmr(String lower, String network) {
  final testnet = network == 'testnet';
  if (lower.startsWith('ntestsapling') || lower.startsWith('ns')) {
    return 'Sapling addresses cannot receive payments on Zecnero. Use a unified address.';
  }
  if (lower.startsWith('nm') || lower.startsWith('n2')) {
    return 'Transparent addresses cannot receive payments on Zecnero. Use a unified address.';
  }
  // Unified address prefix is network-specific: nu1 (mainnet) / nutest1
  // (testnet). This refusal is not mainnet-only: both networks are checked.
  final ok = testnet ? lower.startsWith('nutest1') : lower.startsWith('nu1');
  if (!ok) {
    return testnet
        ? 'That is not a Zecnero testnet unified address. Testnet unified addresses start with nutest1.'
        : 'That is not a Zecnero mainnet unified address. Mainnet unified addresses start with nu1.';
  }
  return null;
}

String? _refusedReasonZec(String lower, String network) {
  final testnet = network == 'testnet';
  // Every prefix below is network-specific:
  //   mainnet: unified u1, Sapling zs1, transparent t1/t3, TEX tex (ZIP 320, mainnet only)
  //   testnet: unified utest1, Sapling ztestsapling1, transparent tm/t2
  // A mainnet prefix on testnet (or the reverse) is refused here; the wallet's own
  // decode on preview remains the authority.
  if (testnet) {
    if (lower.startsWith('utest1')) return null;
    if (lower.startsWith('ztestsapling')) return null;
    if (lower.startsWith('tm') || lower.startsWith('t2')) return null;
    return 'That is not a Zcash testnet address. Testnet addresses start with '
        'utest1 (unified), ztestsapling (Sapling), or tm/t2 (transparent).';
  }
  if (lower.startsWith('u1')) return null;
  if (lower.startsWith('zs1')) return null;
  if (lower.startsWith('tex')) return null;
  if (lower.startsWith('t1') || lower.startsWith('t3')) return null;
  return 'That is not a Zcash address. ZEC addresses start with u1 (unified), '
      'zs1 (Sapling), t1/t3 (transparent) or tex.';
}

/// Per-coin capabilities, so screens ask "does this coin have X?" instead of
/// comparing the coin id inline. A new coin (or a ZEC-only pool such as
/// Ironwood / NU8) adds an entry here and every screen follows.
///
/// Coin ids match the wallet's coin keys: 'zecnero' (ZMR) and 'zcash' (ZEC).
class CoinCaps {
  /// The coin id ('zecnero' | 'zcash').
  final String id;

  /// The display ticker ('ZMR' | 'ZEC').
  final String ticker;

  /// Short name for labels ('Zecnero' | 'Zcash').
  final String name;

  /// Whether transparent addresses can receive payments and be sent from.
  /// ZMR: no (consensus: transparent only exists for coinbase/mining payouts,
  /// which must be shielded before sending). ZEC: yes.
  final bool transparentPayments;

  /// Whether the Sapling pool can be spent on this coin today. ZMR: no — its
  /// Mainnet is Orchard-only from height 1 (`orchard_only_height = Some(1)`),
  /// so Sapling is never spendable (only frozen notes remain, shown as
  /// `sapling_frozen`). ZEC: yes (mainnet keeps Sapling through Nu6.3/NU7).
  final bool sapling;

  /// Whether mining payouts land in this wallet (so "Shield coinbase" applies).
  final bool miningCoinbase;

  /// Whether shielding is required before spending transparent coins.
  /// ZMR: yes (consensus). ZEC: no (optional convenience).
  final bool shieldRequired;

  /// Whether the wallet holds an Orchard pool (both coins today).
  final bool orchard;

  /// Whether a pool beyond Orchard exists (ZEC: Ironwood / NU8). ZMR: no.
  final bool extraShieldedPools;

  /// Whether the Ironwood pool exists (ZEC from Nu6.3; ZIP 258).
  final bool ironwood;

  /// The shielded pool ids this coin has, in display order. Both coins have
  /// Sapling and Orchard; ZEC adds Ironwood (NU7) — this is what a pool picker
  /// iterates, instead of assuming "Sapling + Orchard" everywhere.
  final List<String> pools;

  const CoinCaps({
    required this.id,
    required this.ticker,
    required this.name,
    required this.transparentPayments,
    required this.sapling,
    required this.miningCoinbase,
    required this.shieldRequired,
    required this.orchard,
    required this.extraShieldedPools,
    required this.ironwood,
    required this.pools,
  });

  static const zecnero = CoinCaps(
    id: 'zecnero',
    ticker: 'ZMR',
    name: 'Zecnero',
    transparentPayments: false,
    sapling: false,
    miningCoinbase: true,
    shieldRequired: true,
    orchard: true,
    extraShieldedPools: false,
    ironwood: false,
    pools: ['orchard'],
  );

  static const zcash = CoinCaps(
    id: 'zcash',
    ticker: 'ZEC',
    name: 'Zcash',
    transparentPayments: true,
    sapling: true,
    miningCoinbase: false,
    shieldRequired: false,
    orchard: true,
    extraShieldedPools: true,
    ironwood: true,
    pools: ['sapling', 'orchard', 'ironwood'],
  );

  /// Look up the caps for a coin id; an unknown coin falls back to Zecnero so
  /// a wallet opened before the coin was known still behaves as the original.
  static CoinCaps of(String coin) => coin == 'zcash' ? zcash : zecnero;
}

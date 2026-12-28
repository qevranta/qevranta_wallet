/// The per-coin parameter registry — the Dart half of the v0.3.0 multi-network
/// refactor (phase A1).
///
/// Design contract (mirrors the Rust `Parameters`/`NetworkConstants` layer):
/// NOTHING about a coin may be hardcoded in a screen. Every screen reads the
/// active coin's CoinParams: ticker, address-prefix rules, feature flags,
/// and (later, phase A3) default nodes and unit formatting.
///
/// Phase A1 status: the registry exists and ZMR is registered with exactly
/// the values the screens previously hardcoded, so behavior is unchanged.
/// `zec` is intentionally absent until the Rust parameter layer (A2) lands;
/// registering a second coin without it would let the UI accept addresses
/// the wallet cannot decode — fail closed, register nothing you cannot serve.
///
/// The ACTIVE coin: with one wallet open at a time (Rust-side invariant,
/// simple.rs `WALLET` static), a single `current` is sufficient. wallets.json
/// gains a `coin` field in phase A4; until then only ZMR wallets exist, so the
/// default is the whole truth. `setForWallet` is called on open/create with
/// the wallet entry's coin (falling back to ZMR for pre-0.3.0 entries).
library;

/// Stable lowercase coin ids, used in wallets.json, backups, and the FFI.
abstract final class CoinIds {
  static const zmr = 'zmr';
  // static const zec = 'zec'; // registered when phase A2 lands
}

/// What kind of recipient an address prefix identifies, and whether this
/// coin's consensus allows paying it.
enum RecipientKind { unified, sapling, transparent }

/// How a recipient address beginning with a given prefix is treated.
class PrefixRule {
  final List<String> prefixes;
  final RecipientKind kind;
  final bool payable;
  final String? refusalMessage; // shown when payable is false

  const PrefixRule({
    required this.prefixes,
    required this.kind,
    required this.payable,
    this.refusalMessage,
  });

  bool matches(String addressLower) =>
      prefixes.any(addressLower.startsWith);
}

/// Everything the UI needs about a coin. Fields are immutable and const where
/// possible; instances are registered in [CoinRegistry].
class CoinParams {
  /// Stable id ([CoinIds]).
  final String id;

  /// Short currency code shown next to amounts ("ZMR", "ZEC").
  final String ticker;

  /// Human name for the coin selector ("Zecnero", "Zcash").
  final String displayName;

  /// Networks the create/restore flows offer for this coin.
  /// ZMR kept Testnet (the wallet predates Mainnet launch) and Regtest
  /// (ZMR testing facility). ZEC will be Mainnet-only by owner decision.
  final List<String> networks;

  /// Address-prefix rules, checked longest-first by the Send screen. The
  /// wallet's own preview (Rust) is the authority on validity; these rules
  /// are the instant local refusal layer with coin-appropriate wording.
  final List<PrefixRule> prefixRules;

  /// The message when no prefix rule matches at all.
  final String notRecognizedMessage;

  // ---- Feature flags: hide what a coin does not have ----
  /// Mining pool payouts to a transparent address (ZMR mining flow).
  final bool miningPayouts;

  /// Shield-coinbase / auto-shield flows (mined transparent -> shielded).
  final bool shieldCoinbase;

  /// The "Sapling frozen" balance banner (ZMR Testnet NU2 semantics).
  final bool saplingFrozenBanner;

  const CoinParams({
    required this.id,
    required this.ticker,
    required this.displayName,
    required this.networks,
    required this.prefixRules,
    required this.notRecognizedMessage,
    this.miningPayouts = false,
    this.shieldCoinbase = false,
    this.saplingFrozenBanner = false,
  });
}

/// The registered coins and the active one. Lookup is fail-closed: an
/// unknown id throws rather than defaulting, so a typo in wallets.json can
/// never silently mislabel a wallet.
class CoinRegistry {
  static const _coins = <String, CoinParams>{
    CoinIds.zmr: CoinParams(
      id: CoinIds.zmr,
      ticker: 'ZMR',
      displayName: 'Zecnero',
      networks: ['mainnet', 'testnet'],
      prefixRules: [
        // Sapling: refused on Zecnero — consensus prohibits Sapling
        // payments; a unified address must be used instead.
        PrefixRule(
          prefixes: ['ntestsapling', 'ns'],
          kind: RecipientKind.sapling,
          payable: false,
          refusalMessage:
              'Sapling addresses cannot receive payments on Zecnero. '
              'Use a unified address.',
        ),
        // Transparent: refused on Zecnero for the same reason.
        PrefixRule(
          prefixes: ['n1', 'n3', 'nm', 'n2'],
          kind: RecipientKind.transparent,
          payable: false,
          refusalMessage:
              'Transparent addresses cannot receive payments on Zecnero. '
              'Use a unified address.',
        ),
        // Unified: the only payable kind. mainnet `nu1`, testnet `nutest1`.
        PrefixRule(
          prefixes: ['nutest1', 'nu1'],
          kind: RecipientKind.unified,
          payable: true,
        ),
      ],
      notRecognizedMessage: 'That is not a Zecnero unified address. '
          'Unified addresses start with nu1 (mainnet) or nutest1 (testnet).',
      miningPayouts: true,
      shieldCoinbase: true,
      saplingFrozenBanner: true,
    ),
  };

  static CoinParams _current = _coins[CoinIds.zmr]!;

  /// The coin of the open (or about-to-open) wallet.
  static CoinParams get current => _current;

  /// Look up a registered coin by id. Fail-closed on unknown ids.
  static CoinParams byId(String id) {
    final c = _coins[id];
    if (c == null) {
      throw StateError(
          'Unknown coin "$id". This wallet needs a newer app version.');
    }
    return c;
  }

  /// All registered coins, for the create/restore coin selector.
  static List<CoinParams> get all =>
      _coins.values.toList(growable: false);

  /// Called when a wallet is opened or created. Fail-closed via byId.
  static void setForWallet(String? coinId) {
    _current = byId(coinId ?? CoinIds.zmr);
  }
}

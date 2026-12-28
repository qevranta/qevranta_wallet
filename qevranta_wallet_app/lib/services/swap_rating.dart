// Swap provider scoring — the Dart-side "swap provider file".
//
// This is OUR grading system, not Trocador's. Every rated partner gets three
// component scores (0..100) and a weighted overall score:
//
//   KYC score          how little identity the partner demands
//   privacy            how little it logs / who it shares with
//   spread             how much the trade costs (lower spread = higher score)
//
// Today the component values for Trocador's partner exchanges are DERIVED
// from the fields Trocador already returns (`kycrating`, `logpolicy`,
// `waste`). When more swap providers join (SageSwap when it supports Monero,
// others after), their partners get grades entered in [providerGrades] below
// — our own numbers, not Trocador's. Trocador partners keep deriving from
// Trocador's data, so there is no double bookkeeping.
//
// Nothing here is invented: a partner with no data scores `unknown` ("?")
// rather than a guessed number, and the per-component detail is always shown
// so the number is explainable.

import '../src/rust/api/simple.dart' show SwapExchangeOffer;

/// One partner's three component scores, each 0..100.
class SwapGrade {
  final int kyc;
  final int privacy;
  final int spread;

  const SwapGrade({required this.kyc, required this.privacy, required this.spread});
}

/// Our grades for partners whose data does not come from Trocador.
///
/// Keyed by lower-case provider/partner id. Empty today: Trocador partners
/// derive from Trocador's fields, and SageSwap (not live for Monero yet) has
/// no entries — nothing is guessed. Add entries as providers are onboarded,
/// e.g. `'sageswap': SwapGrade(kyc: 90, privacy: 80, spread: 70)`.
const Map<String, SwapGrade> providerGrades = {};

/// A computed rating shown on an offer.
class SwapRating {
  /// 0..100 overall, or null when there is no data.
  final int? score;

  /// Letter badge: A..D, or "?" when unknown.
  final String grade;

  /// Human explanation of the component scores.
  final String detail;

  const SwapRating({
    required this.score,
    required this.grade,
    required this.detail,
  });

  static const unknown = SwapRating(
    score: null,
    grade: '?',
    detail: 'No rating data from this provider.',
  );
}

/// Trocador's letter grades are A (best) .. D (worst). Blank/unknown is "no
/// data", never a bad grade.
int? _letterToScore(String g) {
  switch (g.trim().toUpperCase()) {
    case 'A':
      return 100;
    case 'B':
      return 70;
    case 'C':
      return 40;
    case 'D':
      return 10;
    default:
      return null;
  }
}

/// Spread -> score: 0% spread = 100, 5% or more = 0, linear between.
int? _spreadToScore(double? waste) {
  if (waste == null) return null;
  if (waste <= 0) return 100;
  if (waste >= 5) return 0;
  return ((5 - waste) / 5 * 100).round();
}

/// Weights: KYC 40, privacy 40, spread 20. Missing components are dropped and
/// the remaining weights re-normalized, so a partial answer still scores.
SwapRating combineGrade({
  int? kyc,
  int? privacy,
  int? spread,
  String note = '',
}) {
  final k = kyc;
  final p = privacy;
  final s = spread;

  var total = 0.0;
  var weight = 0.0;
  if (k != null) {
    total += k * 40;
    weight += 40;
  }
  if (p != null) {
    total += p * 40;
    weight += 40;
  }
  if (s != null) {
    total += s * 20;
    weight += 20;
  }
  if (weight == 0) return SwapRating.unknown;

  final score = (total / weight).round();
  final grade = score >= 85
      ? 'A'
      : score >= 65
          ? 'B'
          : score >= 45
              ? 'C'
              : 'D';

  return SwapRating(
    score: score,
    grade: grade,
    detail: note,
  );
}

/// Build the rating from Trocador's per-exchange fields, plus the readable
/// detail line.
SwapRating gradeFromTrocador({
  required String kycrating,
  required String logpolicy,
  double? waste,
  int? insurance,
}) {
  final kyc = _letterToScore(kycrating);
  final privacy = _letterToScore(logpolicy);
  final spread = _spreadToScore(waste);

  final parts = <String>[];
  if (kycrating.trim().isNotEmpty) parts.add('KYC $kycrating');
  if (logpolicy.trim().isNotEmpty) parts.add('logs $logpolicy');
  if (waste != null) parts.add('spread ${waste.toStringAsFixed(2)}%');
  if (insurance != null) parts.add('insurance $insurance%');

  return combineGrade(kyc: kyc, privacy: privacy, spread: spread,
      note: parts.isEmpty ? 'No rating data from this provider.' : parts.join('  |  '));
}

/// The rating for one partner exchange: our entered grade when we have one
/// (`providerGrades`), otherwise derived from Trocador's data.
SwapRating rateExchange({
  required String partner,
  required String kycrating,
  required String logpolicy,
  double? waste,
  int? insurance,
}) {
  final own = providerGrades[partner.trim().toLowerCase()];
  if (own != null) {
    return combineGrade(
        kyc: own.kyc,
        privacy: own.privacy,
        spread: own.spread,
        note: 'Our grade  |  KYC ${own.kyc}  privacy ${own.privacy}  spread ${own.spread}');
  }
  return gradeFromTrocador(
      kycrating: kycrating, logpolicy: logpolicy, waste: waste, insurance: insurance);
}

/// The top [n] partner exchanges from a provider offer, in provider order
/// (Trocador already ranks them). Each carries its own rating.
class RankedPartner {
  final String partner;
  final String amountTo;
  final SwapRating rating;
  final int? eta;
  final double? waste;

  const RankedPartner({
    required this.partner,
    required this.amountTo,
    required this.rating,
    this.eta,
    this.waste,
  });
}

List<RankedPartner> topPartners(List<SwapExchangeOffer> exchanges, {int n = 5}) {
  final out = <RankedPartner>[];
  for (final e in exchanges.take(n)) {
    out.add(RankedPartner(
      partner: e.exchange,
      amountTo: e.amountTo,
      rating: rateExchange(
        partner: e.exchange,
        kycrating: e.kycrating,
        logpolicy: e.logpolicy,
        waste: e.waste,
        insurance: e.insurance,
      ),
      eta: e.eta,
      waste: e.waste,
    ));
  }
  return out;
}

/// Overall rating for a provider offer: the provider's own grade when we have
/// one in `providerGrades`, else its best partner (first exchange).
SwapRating rateOffer({
  required String provider,
  required List<SwapExchangeOffer> exchanges,
}) {
  final own = providerGrades[provider.trim().toLowerCase()];
  if (own != null) {
    return combineGrade(
        kyc: own.kyc,
        privacy: own.privacy,
        spread: own.spread,
        note: 'Our grade  |  KYC ${own.kyc}  privacy ${own.privacy}  spread ${own.spread}');
  }
  if (exchanges.isEmpty) return SwapRating.unknown;
  return rateExchange(
    partner: exchanges.first.exchange,
    kycrating: exchanges.first.kycrating,
    logpolicy: exchanges.first.logpolicy,
    waste: exchanges.first.waste,
    insurance: exchanges.first.insurance,
  );
}

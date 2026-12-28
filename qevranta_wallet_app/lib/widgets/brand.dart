import 'package:material_ui/material_ui.dart';

/// The ZMR coin mark, as supplied in the Zecnero brand kit. Used only to
/// identify the currency, next to the balance. Never as a bullet, a logo, or
/// in a lockup (brand page, sections 06, 11 and 15).
class ZmrCoin extends StatelessWidget {
  final double size;
  const ZmrCoin({super.key, this.size = 32});

  /// The brand page sets 32 px as the minimum for the full-colour mark on screen.
  static const double _minSize = 32;

  @override
  Widget build(BuildContext context) {
    final s = size < _minSize ? _minSize : size;
    return Image.asset(
      'assets/brand/zmr_coin_64.png',
      width: s,
      height: s,
      semanticLabel: 'ZMR',
      errorBuilder: (context, error, stackTrace) => const Text(
        'ZMR',
        style: TextStyle(fontWeight: FontWeight.bold),
      ),
    );
  }
}

/// The ZEC coin mark (Zcash brand guidelines allow identification use, as for
/// the ZMR mark). Same rules as [ZmrCoin]: identify the currency, never as a
/// bullet, a logo, or in a lockup.
class ZecCoin extends StatelessWidget {
  final double size;
  const ZecCoin({super.key, this.size = 32});

  static const double _minSize = 32;

  @override
  Widget build(BuildContext context) {
    final s = size < _minSize ? _minSize : size;
    return Image.asset(
      'assets/brand/zec_coin_64.png',
      width: s,
      height: s,
      semanticLabel: 'ZEC',
      errorBuilder: (context, error, stackTrace) => const Text(
        'ZEC',
        style: TextStyle(fontWeight: FontWeight.bold),
      ),
    );
  }
}

/// The coin mark for the open wallet's coin: the ZMR mark or the ZEC mark.
class CoinMark extends StatelessWidget {
  final String coin;
  final double size;
  const CoinMark({super.key, required this.coin, this.size = 32});

  @override
  Widget build(BuildContext context) {
    return coin == 'zcash'
        ? ZecCoin(size: size)
        : ZmrCoin(size: size);
  }
}

/// The attribution and disclaimer required wherever the coin mark appears
/// (brand page, section 15). The ZMR wording is fixed, so do not edit it.
class BrandNotice extends StatelessWidget {
  const BrandNotice({super.key, this.coin = 'zecnero'});

  /// The open wallet's coin; the ZMR notice is the default.
  final String coin;

  static const String text =
      'Qevranta Wallet is independent software. It is not affiliated with or '
      'endorsed by Zecnero. ZMR and the Zecnero coin mark belong to the Zecnero '
      'project and are used here to identify the currency. Zecnero and the '
      'Zecnero logo are marks of the Zecnero project.';

  static const String zecText =
      'Qevranta Wallet is independent software. It is not affiliated with or '
      'endorsed by the Zcash project or the Electric Coin Company. ZEC and the '
      'Zcash coin mark are used here to identify the currency.';

  @override
  Widget build(BuildContext context) {
    return Text(
      coin == 'zcash' ? zecText : text,
      textAlign: TextAlign.center,
      style: const TextStyle(
        fontSize: 11,
        height: 1.4,
        color: Color(0xFFA6A6A6),
      ),
    );
  }
}
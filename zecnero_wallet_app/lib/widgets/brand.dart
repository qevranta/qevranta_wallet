import 'package:material_ui/material_ui.dart';

/// The Qevranta logo banner. Shown on the wallet picker / welcome screen.
///
/// The source artwork is a full lockup on an opaque dark-navy field, so it is
/// presented as an inset rounded card rather than floating text: the field
/// reads as a deliberate banner against the scaffold background.
class QevrantaBanner extends StatelessWidget {
  const QevrantaBanner({super.key});

  @override
  Widget build(BuildContext context) {
    return ClipRRect(
      borderRadius: BorderRadius.circular(16),
      child: Image.asset(
        'assets/brand/qevranta_logo.png',
        fit: BoxFit.cover,
        semanticLabel: 'Qevranta Wallet — privacy and security crypto wallet',
        errorBuilder: (context, error, stackTrace) => const SizedBox.shrink(),
      ),
    );
  }
}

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

/// The attribution and disclaimer required wherever the coin mark appears
/// (brand page, section 15). The wording is fixed, so do not edit it.
class BrandNotice extends StatelessWidget {
  const BrandNotice({super.key});

  static const String text =
      'Qevranta Wallet is independent software. It is not affiliated with or '
      'endorsed by Zecnero. ZMR and the Zecnero coin mark belong to the Zecnero '
      'project and are used here to identify the currency. Zecnero and the '
      'Zecnero logo are marks of the Zecnero project.';

  @override
  Widget build(BuildContext context) {
    return const Text(
      text,
      textAlign: TextAlign.center,
      style: TextStyle(
        fontSize: 11,
        height: 1.4,
        color: Color(0xFFA6A6A6),
      ),
    );
  }
}
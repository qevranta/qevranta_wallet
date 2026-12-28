import 'package:flutter_test/flutter_test.dart';
import 'package:qevranta_wallet_app/services/coin_caps.dart';

void main() {
  test('Zecnero caps: mandatory shielding, no transparent payments', () {
    final c = CoinCaps.of('zecnero');
    expect(c.ticker, 'ZMR');
    expect(c.transparentPayments, isFalse);
    expect(c.shieldRequired, isTrue);
    expect(c.miningCoinbase, isTrue);
    expect(c.extraShieldedPools, isFalse);
    expect(c.ironwood, isFalse);
    expect(c.sapling, isFalse);
    expect(c.pools, ['orchard']);
  });

  test('Zcash caps: optional shield, transparent payments, extra pools', () {
    final c = CoinCaps.of('zcash');
    expect(c.ticker, 'ZEC');
    expect(c.transparentPayments, isTrue);
    expect(c.shieldRequired, isFalse);
    expect(c.miningCoinbase, isFalse);
    expect(c.extraShieldedPools, isTrue);
    expect(c.ironwood, isTrue);
    expect(c.sapling, isTrue);
    expect(c.pools, contains('ironwood'));
  });

  test('unknown coin falls back to Zecnero', () {
    expect(CoinCaps.of('something').id, 'zecnero');
  });
}

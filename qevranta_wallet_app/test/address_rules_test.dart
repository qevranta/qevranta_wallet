import 'package:flutter_test/flutter_test.dart';
import 'package:qevranta_wallet_app/services/address_rules.dart';

void main() {
  group('Zecnero (ZMR) rules', () {
    test('unified mainnet and testnet pass', () {
      expect(refusedReasonForAddress('nu1abcdef', coin: 'zecnero', network: 'mainnet'), isNull);
      expect(refusedReasonForAddress('nutest1abcdef', coin: 'zecnero', network: 'testnet'), isNull);
    });

    test('Sapling and transparent are refused', () {
      expect(refusedReasonForAddress('ns1abc', coin: 'zecnero', network: 'mainnet'), isNotNull);
      expect(refusedReasonForAddress('nmabcd', coin: 'zecnero', network: 'mainnet'), isNotNull);
    });

    test('a ZEC unified address is refused as not a Zecnero address', () {
      expect(refusedReasonForAddress('u1abcdef', coin: 'zecnero', network: 'mainnet'), isNotNull);
    });

    test('unified address prefixes are network-specific', () {
      // nutest1 is a testnet UA: refused on a mainnet wallet.
      expect(refusedReasonForAddress('nutest1abcdef', coin: 'zecnero', network: 'mainnet'), isNotNull);
      // nu1 is a mainnet UA: refused on a testnet wallet.
      expect(refusedReasonForAddress('nu1abcdef', coin: 'zecnero', network: 'testnet'), isNotNull);
    });
  });

  group('Zcash (ZEC) rules', () {
    test('unified, Sapling and transparent all pass', () {
      expect(refusedReasonForAddress('u1abcdef', coin: 'zcash', network: 'mainnet'), isNull);
      expect(refusedReasonForAddress('zs1abcdef', coin: 'zcash', network: 'mainnet'), isNull);
      expect(refusedReasonForAddress('t1abcdef', coin: 'zcash', network: 'mainnet'), isNull);
      expect(refusedReasonForAddress('t3abcdef', coin: 'zcash', network: 'mainnet'), isNull);
      expect(refusedReasonForAddress('utest1abcdef', coin: 'zcash', network: 'testnet'), isNull);
      expect(refusedReasonForAddress('ztestsapling1abcdef', coin: 'zcash', network: 'testnet'), isNull);
    });

    test('a Zecnero unified address is refused on a ZEC wallet', () {
      expect(refusedReasonForAddress('nu1abcdef', coin: 'zcash', network: 'mainnet'), isNotNull);
    });

    test('TEX is mainnet only', () {
      expect(refusedReasonForAddress('tex1abcdef', coin: 'zcash', network: 'mainnet'), isNull);
      expect(refusedReasonForAddress('tex1abcdef', coin: 'zcash', network: 'testnet'), isNotNull);
    });
  });

  test('mixed case and empty are refused', () {
    expect(refusedReasonForAddress('', coin: 'zcash', network: 'mainnet'), isNotNull);
    expect(refusedReasonForAddress('U1AbCdEf', coin: 'zcash', network: 'mainnet'), isNotNull);
  });
}

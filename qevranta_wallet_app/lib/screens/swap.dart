// The Swap screen.
//
// Layout (top to bottom):
//   - direction toggle: "Send wallet coin" (wallet -> external) or
//     "Receive to wallet" (external -> wallet)
//   - sender section:  coin + address
//   - receiver section: coin + address
//   - amount + Get quotes
//   - ranked provider offers, each with a rating badge
//   - create -> deposit address to pay
//   - recorded swaps with a Refresh status button
//   - disclaimer at the bottom
//
// The wallet side of a swap is the open wallet (ZEC shielded by default,
// ZEC transparent optional; ZMR is listed for the future). The external side
// is any of XMR / BTC / LTC / BCH / ETH. All quoting goes through the Rust
// FFI (`swapQuote` etc.), which talks to Trocador / SageSwap over the
// in-process Tor proxy - never through a Qevranta server.

import 'package:material_ui/material_ui.dart';

import '../main.dart';
import '../services/swap_rating.dart';
import '../services/wallet_service.dart';
import '../src/rust/api/simple.dart' as rust;

class SwapScreen extends StatefulWidget {
  const SwapScreen({super.key});

  @override
  State<SwapScreen> createState() => _SwapScreenState();
}

/// Which way the swap goes.
enum SwapDirection { walletToExternal, externalToWallet }

class _SwapScreenState extends State<SwapScreen> {
  SwapDirection _dir = SwapDirection.externalToWallet;

  // Coins on each side, keyed by SwapCoin key ("zec_shielded", "xmr", ...).
  // `_walletCoin` is left empty until the open wallet's coin is read, so the
  // screen never flashes a ZEC assumption over a ZMR wallet.
  String _walletCoin = '';
  String _externalCoin = 'xmr';

  /// The open wallet's own coin family, from `SwapAddress.coin` ("zec_shielded"
  /// for a Zcash wallet, "zmr" for a Zecnero wallet). Drives the wallet-side
  /// coin choices instead of being inferred from the selected coin.
  String _walletKind = '';

  // Addresses: the wallet side defaults to the open wallet's address for the
  // chosen coin; the external side is the user's other-wallet payout address.
  final _walletAddr = TextEditingController();
  final _externalAddr = TextEditingController();
  final _amount = TextEditingController();

  String _walletAddrLabel = 'Open wallet address';

  bool _busy = false;
  String _status = '';
  rust.SwapQuoteResult? _quotes;
  List<rust.SwapRecord> _records = [];

  @override
  void initState() {
    super.initState();
    _loadWalletAddress();
    _loadRecords();
  }

  @override
  void dispose() {
    _walletAddr.dispose();
    _externalAddr.dispose();
    _amount.dispose();
    super.dispose();
  }

  /// Prefill the wallet side from the open wallet (shielded address by default).
  Future<void> _loadWalletAddress() async {
    try {
      final def = await WalletService.swapDefaultAddress();
      if (!mounted) return;
      setState(() {
        _walletKind = def.coin;
        _walletCoin = def.coin;
        _walletAddr.text = def.address;
        _walletAddrLabel = def.label;
      });
    } catch (e) {
      if (mounted) setState(() => _status = 'No open wallet: $e');
    }
  }

  /// Changes the external-side coin and invalidates any quote on screen: an
  /// offer for the old pair must never be redeemable after the coin changes.
  void _setExternalCoin(String coin) {
    setState(() {
      _externalCoin = coin;
      _quotes = null;
      _status = '';
    });
  }

  /// When the wallet-side coin changes, re-fetch the matching address for
  /// that coin (shielded -> unified, transparent -> P2PKH).
  Future<void> _setWalletCoin(String coin) async {
    // Changing the coin invalidates any quote on screen: an offer for the old
    // coin must never be redeemable with the new coin's addresses.
    setState(() {
      _walletCoin = coin;
      _quotes = null;
      _status = '';
    });
    try {
      final a = await WalletService.swapAddress(coin: coin);
      // A slower fetch for a coin the user has since left must not overwrite the current one (item 72).
      if (!mounted || coin != _walletCoin) return;
      setState(() => _walletAddr.text = a);
    } catch (e) {
      // Could not fetch an address for the new coin: clear the stale one rather
      // than leave the previous coin's address in place under the new label.
      if (mounted && coin == _walletCoin) {
        setState(() {
          _walletAddr.text = '';
          _status = 'Could not load the $coin address: $e';
        });
      }
    }
  }

  Future<void> _loadRecords() async {
    try {
      final r = await WalletService.swapList();
      if (mounted) setState(() => _records = r);
    } catch (_) {}
  }

  /// The coin on each end of the swap for the current direction.
  String get _fromCoin =>
      _dir == SwapDirection.walletToExternal ? _walletCoin : _externalCoin;
  String get _toCoin =>
      _dir == SwapDirection.walletToExternal ? _externalCoin : _walletCoin;

  /// The payout address: where the received coin goes.
  String get _payoutAddress => _dir == SwapDirection.walletToExternal
      ? _externalAddr.text.trim()
      : _walletAddr.text.trim();

  /// The refund address: where a failed swap's from-coin can come back.
  /// On the wallet side it is the open wallet's address for the from coin;
  /// on the external side the user's other-wallet address.
  String get _refundAddress => _dir == SwapDirection.walletToExternal
      ? _walletAddr.text.trim()
      : _externalAddr.text.trim();

  Future<void> _quote() async {
    // The wallet side must be known before quoting: with no open wallet (or one
    // still loading) there is no wallet coin to swap from/to.
    if (_walletCoin.isEmpty) {
      _warn('No open wallet: open or create a wallet before swapping.');
      return;
    }
    final amount = _amount.text.trim();
    if (amount.isEmpty) {
      _warn('Enter an amount first.');
      return;
    }
    final fromCoin = _fromCoin;
    final toCoin = _toCoin;
    setState(() {
      _busy = true;
      _status = 'Getting quotes...';
      _quotes = null;
    });
    try {
      final q = await WalletService.swapQuote(
        fromCoin: fromCoin,
        toCoin: toCoin,
        amount: amount,
      );
      // A quote for a pair or amount the user has since changed must not show as current (item 71).
      if (!mounted) return;
      if (_fromCoin != fromCoin || _toCoin != toCoin || _amount.text.trim() != amount) return;
      setState(() {
        _quotes = q;
        _status = q.offers.isEmpty
            ? (q.notes.isEmpty
                ? 'No available swaps for that pair right now.'
                : 'No available swaps for that pair right now.  '
                    '${q.notes.join('  |  ')}')
            : '${q.offers.length} offer${q.offers.length == 1 ? '' : 's'} ranked below.';
      });
    } catch (e) {
      if (mounted) setState(() => _status = 'Quote failed: $e');
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Future<void> _create(rust.SwapProviderOffer o) async {
    final payout = _payoutAddress;
    if (payout.isEmpty) {
      _warn('Enter the address that should receive the swap.');
      return;
    }
    // Trocador takes a refund address; pass the wallet-side address for the
    // from coin when it is known (empty string is not accepted by the API).
    final refund = _refundAddress.isEmpty ? null : _refundAddress;
    // Nothing is created at the provider until the user has checked where the funds go.
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: const Text('Confirm swap'),
        content: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text('Send ${o.amountFrom} ${_coinLabel(o.fromCoin)}'),
            Text('Receive about ${o.amountTo} ${_coinLabel(o.toCoin)}'),
            Text('Provider: ${o.provider}'),
            const SizedBox(height: 12),
            const Text('Payout address:'),
            SelectableText(payout, style: const TextStyle(fontSize: 12)),
          ],
        ),
        actions: [
          TextButton(
              onPressed: () => Navigator.pop(ctx, false),
              child: const Text('Cancel')),
          FilledButton(
              onPressed: () => Navigator.pop(ctx, true),
              child: const Text('Create swap')),
        ],
      ),
    );
    if (confirmed != true || !mounted) return;
    setState(() {
      _busy = true;
      _status = 'Creating swap with ${o.provider}...';
    });
    try {
      final rec = await WalletService.swapCreate(
        fromCoin: o.fromCoin,
        toCoin: o.toCoin,
        amountFrom: o.amountFrom,
        provider: o.provider,
        quoteId: o.quoteId,
        payoutAddress: payout,
        refundAddress: refund,
      );
      if (!mounted) return;
      setState(() {
        _records = [rec, ..._records.where((r) => r.id != rec.id)];
        _status = 'Swap created. Send exactly ${rec.amountFrom} '
            '${_coinLabel(o.fromCoin)} to the deposit address below.';
        _lastCreated = rec;
      });
    } catch (e) {
      if (mounted) setState(() => _status = 'Create failed: $e');
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  rust.SwapRecord? _lastCreated;

  Future<void> _refreshStatus(rust.SwapRecord r) async {
    try {
      final s = await WalletService.swapStatus(id: r.id);
      if (!mounted) return;
      setState(() {
        _records = [s, ..._records.where((x) => x.id != s.id)];
        if (_lastCreated?.id == s.id) _lastCreated = s;
      });
    } catch (e) {
      _warn('Status check failed: $e');
    }
  }

  void _warn(String msg) {
    if (!mounted) return;
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(content: Text(msg), duration: const Duration(seconds: 5)),
    );
  }

  String _coinLabel(String key) {
    switch (key) {
      case 'zec_shielded':
        return 'ZEC (shielded)';
      case 'zec_transparent':
        return 'ZEC (transparent)';
      case 'zmr':
        return 'ZMR';
      case 'xmr':
        return 'XMR';
      case 'btc':
        return 'BTC';
      case 'ltc':
        return 'LTC';
      case 'bch':
        return 'BCH';
      case 'eth':
        return 'ETH';
      default:
        return key;
    }
  }

  /// Wallet-side coin choices for the open wallet. ZEC has two forms; ZMR only
  /// one (no provider carries it yet, but it is listed and quoting simply comes
  /// back with no offers). Driven by the wallet's own coin family (`_walletKind`),
  /// never by a ZEC default, so a ZMR wallet is never shown as ZEC.
  List<String> get _walletCoins => _walletKind.startsWith('zec')
      ? const ['zec_shielded', 'zec_transparent']
      : _walletKind == 'zmr'
          ? const ['zmr']
          : const [];

  static const _externalCoins = ['xmr', 'btc', 'ltc', 'bch', 'eth'];

  Widget _coinPicker({
    required String label,
    required String value,
    required List<String> options,
    required ValueChanged<String> onChanged,
  }) {
    // The wallet-side choices are unknown for a moment after opening the screen
    // (the open wallet's coin is read first), and a locked/absent wallet has
    // none at all. Never hand the dropdown a value it does not list: fall back
    // to the first real choice, or show an empty, disabled field.
    final safe = options.contains(value)
        ? value
        : (options.isEmpty ? null : options.first);
    return DropdownButtonFormField<String>(
      // Keyed on the resolved value: DropdownButtonFormField keeps its first
      // initialValue in its FormField state, so without this the picker would
      // stay blank after the open wallet's coin arrives asynchronously (or stale
      // after the wallet-side coin changes).
      key: ValueKey('$label/$safe'),
      initialValue: safe,
      decoration: InputDecoration(
        labelText: options.isEmpty ? '$label (no wallet open)' : label,
        border: const OutlineInputBorder(),
        isDense: true,
      ),
      items: [
        for (final c in options)
          DropdownMenuItem(value: c, child: Text(_coinLabel(c))),
      ],
      onChanged: safe == null
          ? null
          : (v) {
              if (v != null) onChanged(v);
            },
    );
  }

  Widget _section({
    required String title,
    required String addressLabel,
    required TextEditingController address,
    required Widget coinPicker,
    String? note,
  }) {
    return Container(
      padding: const EdgeInsets.all(14),
      decoration: BoxDecoration(
        color: kCard,
        borderRadius: BorderRadius.circular(12),
      ),
      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Text(title,
            style: const TextStyle(
                color: Colors.white70, fontSize: 12, fontWeight: FontWeight.w600)),
        const SizedBox(height: 10),
        coinPicker,
        const SizedBox(height: 10),
        TextField(
          controller: address,
          decoration: InputDecoration(
            labelText: addressLabel,
            border: const OutlineInputBorder(),
            isDense: true,
          ),
          style: const TextStyle(fontFamily: 'monospace', fontSize: 12),
        ),
        if (note != null) ...[
          const SizedBox(height: 6),
          Text(note,
              style: const TextStyle(color: Colors.white54, fontSize: 11)),
        ],
      ]),
    );
  }

  /// Rating for a provider offer, built from its partner exchanges.
  SwapRating _offerRating(rust.SwapProviderOffer o) =>
      rateOffer(provider: o.provider, exchanges: o.exchanges);

  Widget _offerCard(rust.SwapProviderOffer o) {
    final rating = _offerRating(o);
    final best = o.exchanges.isNotEmpty ? o.exchanges.first : null;
    final partners = topPartners(o.exchanges, n: 5);
    return Container(
      margin: const EdgeInsets.only(bottom: 12),
      padding: const EdgeInsets.all(14),
      decoration: BoxDecoration(
        color: kCard,
        borderRadius: BorderRadius.circular(12),
        border: Border.all(color: kAccent.withValues(alpha: 0.5)),
      ),
      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Row(children: [
          Expanded(
            child: Text(
              o.provider.toUpperCase(),
              style: const TextStyle(fontWeight: FontWeight.w700, fontSize: 13),
            ),
          ),
          _ratingBadge(rating),
        ]),
        const SizedBox(height: 8),
        Text(
          'Send ${o.amountFrom} ${_coinLabel(o.fromCoin)}  ->  '
          'receive ${o.amountTo} ${_coinLabel(o.toCoin)}',
          style: const TextStyle(fontSize: 13),
        ),
        if (best != null &&
            (best.eta != null || best.waste != null || best.insurance != null))
          Padding(
            padding: const EdgeInsets.only(top: 4),
            child: Text(
              [
                if (best.eta != null) '~${best.eta} min',
                if (best.waste != null) 'spread ${best.waste!.toStringAsFixed(2)}%',
                if (best.insurance != null) 'insurance ${best.insurance}%',
              ].join('  |  '),
              style: const TextStyle(color: Colors.white54, fontSize: 11),
            ),
          ),
        if (rating.detail.isNotEmpty)
          Padding(
            padding: const EdgeInsets.only(top: 4),
            child: Text(rating.detail,
                style: const TextStyle(color: Colors.white54, fontSize: 11)),
          ),
        if (partners.isNotEmpty) ...[
          const SizedBox(height: 10),
          const Text('Top partners',
              style: TextStyle(color: Colors.white70, fontSize: 11)),
          const SizedBox(height: 4),
          ...partners.map(_partnerRow),
        ],
        const SizedBox(height: 10),
        Align(
          alignment: Alignment.centerRight,
          child: FilledButton(
            onPressed: _busy ? null : () => _create(o),
            child: const Text('Use this offer'),
          ),
        ),
      ]),
    );
  }

  Widget _partnerRow(RankedPartner p) {
    return Padding(
      padding: const EdgeInsets.only(top: 4),
      child: Row(children: [
        _ratingBadge(p.rating, compact: true),
        const SizedBox(width: 8),
        Expanded(
          child: Text(p.partner,
              style: const TextStyle(fontSize: 12),
              overflow: TextOverflow.ellipsis),
        ),
        Text('${p.amountTo}  ${p.eta != null ? '~${p.eta} min' : ''}',
            style: const TextStyle(color: Colors.white54, fontSize: 11)),
      ]),
    );
  }

  Widget _ratingBadge(SwapRating r, {bool compact = false}) {
    // A = green, B = light green, C = amber, D = red, ? = grey.
    final color = switch (r.grade) {
      'A' => Colors.greenAccent,
      'B' => Colors.lightGreenAccent,
      'C' => Colors.amberAccent,
      _ => r.grade == '?' ? Colors.white38 : Colors.redAccent,
    };
    return Container(
      padding: EdgeInsets.symmetric(
          horizontal: compact ? 6 : 8, vertical: compact ? 2 : 3),
      decoration: BoxDecoration(
        color: color.withValues(alpha: 0.15),
        borderRadius: BorderRadius.circular(20),
        border: Border.all(color: color),
      ),
      child: Text(
        r.score == null
            ? 'rating ?'
            : (compact ? '${r.grade} ${r.score}' : '${r.grade}  ${r.score}'),
        style: TextStyle(
            color: color,
            fontSize: compact ? 10 : 11,
            fontWeight: FontWeight.w700),
      ),
    );
  }

  Widget _recordTile(rust.SwapRecord r) {
    final finalStatus = const {
      'finished',
      'failed',
      'expired',
      'halted',
      'refunded',
    }.contains(r.status.toLowerCase());
    return Container(
      margin: const EdgeInsets.only(bottom: 10),
      padding: const EdgeInsets.all(12),
      decoration: BoxDecoration(
        color: kCard,
        borderRadius: BorderRadius.circular(10),
      ),
      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Row(children: [
          Expanded(
            child: Text(
              '${_coinLabel(r.fromCoin)} -> ${_coinLabel(r.toCoin)}  (${r.provider})',
              style: const TextStyle(fontSize: 12, fontWeight: FontWeight.w600),
            ),
          ),
          Text(r.status,
              style: TextStyle(
                  fontSize: 12,
                  color: finalStatus ? Colors.white70 : Colors.amberAccent)),
        ]),
        const SizedBox(height: 4),
        Text('${r.amountFrom} -> ${r.amountTo}',
            style: const TextStyle(fontSize: 12)),
        if (r.depositAddress.isNotEmpty) ...[
          const SizedBox(height: 6),
          const Text('Pay to (deposit address)',
              style: TextStyle(color: Colors.white54, fontSize: 11)),
          SelectableText(r.depositAddress,
              style: const TextStyle(fontFamily: 'monospace', fontSize: 11)),
        ],
        if (!finalStatus)
          Padding(
            padding: const EdgeInsets.only(top: 8),
            child: Align(
              alignment: Alignment.centerRight,
              child: TextButton(
                onPressed: () => _refreshStatus(r),
                child: const Text('Refresh status'),
              ),
            ),
          ),
      ]),
    );
  }

  @override
  Widget build(BuildContext context) {
    final isWalletToExternal = _dir == SwapDirection.walletToExternal;

    return Scaffold(
      appBar: AppBar(title: const Text('Swap')),
      body: SingleChildScrollView(
        padding: const EdgeInsets.all(20),
        child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          // Direction toggle
          SegmentedButton<SwapDirection>(
            segments: const [
              ButtonSegment(
                value: SwapDirection.externalToWallet,
                label: Text('Receive to wallet'),
                icon: Icon(Icons.call_received),
              ),
              ButtonSegment(
                value: SwapDirection.walletToExternal,
                label: Text('Send from wallet'),
                icon: Icon(Icons.call_made),
              ),
            ],
            selected: {_dir},
            onSelectionChanged: (s) => setState(() {
              _dir = s.first;
              _quotes = null;
            }),
          ),
          const SizedBox(height: 16),

          // Sender section: the coin being swapped FROM.
          if (isWalletToExternal) ...[
            _section(
              title: 'SENDER  (from the open wallet)',
              addressLabel: _walletAddrLabel,
              address: _walletAddr,
              coinPicker: _coinPicker(
                label: 'Wallet coin',
                value: _walletCoin,
                options: _walletCoins,
                onChanged: _setWalletCoin,
              ),
            ),
            const SizedBox(height: 12),
            _section(
              title: 'RECEIVER  (external wallet)',
              addressLabel: 'Address to receive the swapped coin',
              address: _externalAddr,
              coinPicker: _coinPicker(
                label: 'External coin',
                value: _externalCoin,
                options: _externalCoins,
                onChanged: _setExternalCoin,
              ),
              note: 'This address receives the converted funds.',
            ),
          ] else ...[
            _section(
              title: 'SENDER  (external wallet)',
              addressLabel: 'Your address for the coin you send',
              address: _externalAddr,
              coinPicker: _coinPicker(
                label: 'External coin',
                value: _externalCoin,
                options: _externalCoins,
                onChanged: _setExternalCoin,
              ),
              note: 'This address is used for the swap refund if the swap fails.',
            ),
            const SizedBox(height: 12),
            _section(
              title: 'RECEIVER  (open wallet)',
              addressLabel: _walletAddrLabel,
              address: _walletAddr,
              coinPicker: _coinPicker(
                label: 'Wallet coin',
                value: _walletCoin,
                options: _walletCoins,
                onChanged: _setWalletCoin,
              ),
              note: 'Converted funds arrive at this address.',
            ),
          ],

          const SizedBox(height: 16),
          TextField(
            controller: _amount,
            keyboardType: const TextInputType.numberWithOptions(decimal: true),
            decoration: InputDecoration(
              labelText: _coinLabel(_fromCoin).isEmpty
                  ? 'Amount to send'
                  : 'Amount to send (${_coinLabel(_fromCoin)})',
              border: const OutlineInputBorder(),
            ),
          ),
          const SizedBox(height: 12),
          if (_busy)
            const Center(child: CircularProgressIndicator())
          else
            FilledButton(
              onPressed: _quote,
              child: const Text('Get quotes'),
            ),
          if (_status.isNotEmpty) ...[
            const SizedBox(height: 12),
            Text(_status,
                style: const TextStyle(color: Colors.white70, fontSize: 12)),
          ],

          // Offers
          if (_quotes != null && _quotes!.offers.isNotEmpty) ...[
            const SizedBox(height: 20),
            const Text('Ranked offers',
                style: TextStyle(color: Colors.white70, fontSize: 12)),
            const SizedBox(height: 8),
            ..._quotes!.offers.map(_offerCard),
            if (_quotes!.notes.isNotEmpty)
              Padding(
                padding: const EdgeInsets.only(bottom: 8),
                child: Text(_quotes!.notes.join('  |  '),
                    style: const TextStyle(color: Colors.white54, fontSize: 11)),
              ),
          ],

          // Created swap
          if (_lastCreated != null) ...[
            const SizedBox(height: 20),
            const Text('Send to this deposit address',
                style: TextStyle(color: Colors.white70, fontSize: 12)),
            const SizedBox(height: 8),
            Container(
              padding: const EdgeInsets.all(14),
              decoration: BoxDecoration(
                color: kCard,
                borderRadius: BorderRadius.circular(12),
                border: Border.all(color: Colors.greenAccent),
              ),
              child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                SelectableText(_lastCreated!.depositAddress,
                    style: const TextStyle(fontFamily: 'monospace', fontSize: 12)),
                const SizedBox(height: 8),
                Text(
                  'Send exactly ${_lastCreated!.amountFrom} '
                  '${_coinLabel(_lastCreated!.fromCoin)}. '
                  'Status: ${_lastCreated!.status}',
                  style: const TextStyle(fontSize: 12),
                ),
              ]),
            ),
          ],

          // Past swaps
          if (_records.isNotEmpty) ...[
            const SizedBox(height: 24),
            const Text('Your swaps',
                style: TextStyle(color: Colors.white70, fontSize: 12)),
            const SizedBox(height: 8),
            ..._records.map(_recordTile),
          ],

          // Disclaimer (required)
          const SizedBox(height: 24),
          const Divider(),
          const SizedBox(height: 8),
          const Text(
            'Swap providers (Trocador, SageSwap and their partner exchanges) '
            'have their own terms of service, which apply to any swap you '
            'make. Qevranta is not the swap provider and cannot reverse, '
            'cancel or guarantee a swap. We will assist with any issues '
            'where possible.',
            style: TextStyle(color: Colors.white54, fontSize: 11),
          ),
          const SizedBox(height: 24),
        ]),
      ),
    );
  }
}

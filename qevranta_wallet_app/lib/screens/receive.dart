import 'package:material_ui/material_ui.dart';
import 'package:qr_flutter/qr_flutter.dart';
import '../services/coin_caps.dart';
import '../services/wallet_service.dart';
import '../services/wallet_store.dart' show kDefaultCoin;
import '../widgets/reveal.dart';

class ReceiveScreen extends StatefulWidget {
  /// The open wallet's coin ('zecnero' | 'zcash'). Passed in by Home, which
  /// already knows it, so the title and the coin-specific notes are right on
  /// the first frame instead of flashing the original coin's defaults.
  final String coin;

  const ReceiveScreen({super.key, this.coin = kDefaultCoin});

  @override
  State<ReceiveScreen> createState() => _ReceiveScreenState();
}

class _ReceiveScreenState extends State<ReceiveScreen> {
  /// The current unified (shielded) receive address.
  String _address = '';

  /// The current transparent receive address (`transparentPayments` coins
  /// only). Loaded on demand the first time Transparent is shown, then kept.
  String _transparent = '';

  String _status = 'Generating fresh address...';
  bool _busy = false;

  /// Which address the QR shows. Default remains the shielded one.
  bool _showTransparent = false;

  @override
  void initState() {
    super.initState();
    _loadCoin();
    _load();
  }

  Future<void> _load() async {
    setState(() {
      _busy = true;
      _status = 'Generating fresh address...';
    });
    try {
      // While a scan holds the wallet, the FFI serves the cached current
      // address rather than deriving a new one. Label it truthfully.
      final syncing = await WalletService.isSyncing();
      final a = await WalletService.receiveAddress();
      if (!mounted) return;
      setState(() {
        _address = a;
        _status = syncing
            ? 'Your current address (a fresh one can be made after the sync).'
            : 'A new address for this payment. Refresh for another.';
      });
    } catch (e) {
      if (!mounted) return;
      setState(() => _status = 'Error: $e');
    } finally {
      if (mounted) setState(() => _busy = false);
    }
    // Keep the transparent view in step when it is the one being shown.
    if (_showTransparent && _caps.transparentPayments) await _loadTransparent();
  }

  /// The current transparent receive address. Unlike the shielded one it is a
  /// stable per-wallet address, so it is fetched on demand and reused until the
  /// wallet next has to hand out a fresh one (the same rule as `receive_address`).
  Future<void> _loadTransparent() async {
    setState(() => _busy = true);
    try {
      final a = await WalletService.miningAddress();
      if (!mounted) return;
      setState(() {
        _transparent = a;
        _status = 'Transparent address - anyone can see payments sent here.';
      });
    } catch (e) {
      if (!mounted) return;
      setState(() => _status = 'Error: $e');
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  /// The open wallet's coin capabilities, loaded once for the ticker and the
  /// coin-specific receive notes. Seeded from the coin Home passed in so the
  /// first frame already has the right ticker, then refreshed from the open
  /// wallet in case it changed.
  late CoinCaps _caps = CoinCaps.of(widget.coin);

  Future<void> _loadCoin() async {
    try {
      final c = await WalletService.coin();
      if (mounted) setState(() => _caps = CoinCaps.of(c));
    } catch (_) {
      // No wallet open, or it cannot be read: keep the original-coin defaults.
    }
  }

  Future<void> _toggleAddress() async {
    if (!_caps.transparentPayments || _busy) return;
    final next = !_showTransparent;
    setState(() => _showTransparent = next);
    if (next && _transparent.isEmpty) {
      await _loadTransparent();
    } else if (!next) {
      setState(() => _status = 'A new address for this payment. Refresh for another.');
    }
  }

  @override
  Widget build(BuildContext context) {
    final String shown = _showTransparent ? _transparent : _address;
    final bool hasAddress = shown.isNotEmpty;
    return Scaffold(
      appBar: AppBar(
        title: Text('Receive ${_caps.ticker}'),
        actions: [
          IconButton(
            tooltip: 'Generate new address',
            icon: const Icon(Icons.refresh),
            // Enabled whenever the screen is not busy, including after a
            // failed load (address empty). Before, an error left the button
            // dead until the user left the screen and came back.
            onPressed: _busy ? null : _load,
          ),
        ],
      ),
      body: Center(
        child: Padding(
          padding: const EdgeInsets.all(24),
          child: Column(mainAxisSize: MainAxisSize.min, children: [
            if (_busy && !hasAddress)
              const CircularProgressIndicator()
            else if (hasAddress) ...[
              QrImageView(
                data: shown,
                size: 220,
                backgroundColor: Colors.white,
              ),
              const SizedBox(height: 20),
              RevealText(data: shown),
            ],
            const SizedBox(height: 12),
            // Shielded / Transparent switch. ZEC only: ZMR has no transparent
            // receive address (its t-address is the mining payout in Settings).
            if (_caps.transparentPayments) ...[
              Row(
                mainAxisAlignment: MainAxisAlignment.center,
                children: [
                  SegmentedButton<bool>(
                    segments: const [
                      ButtonSegment(value: false, label: Text('Shielded')),
                      ButtonSegment(value: true, label: Text('Transparent')),
                    ],
                    selected: {_showTransparent},
                    onSelectionChanged: (_) => _toggleAddress(),
                  ),
                ],
              ),
              const SizedBox(height: 8),
              Text(
                _showTransparent
                    ? 'Transparent address. Anyone can see payments sent here. '
                        'For privacy, prefer the shielded address.'
                    : 'Shielded address. Payments to it are private. '
                        'Use Transparent only when the payer cannot send to a shielded address.',
                textAlign: TextAlign.center,
                style: const TextStyle(color: Colors.white54, fontSize: 11),
              ),
            ],
            const SizedBox(height: 16),
            Text(_status,
                textAlign: TextAlign.center,
                style: const TextStyle(color: Colors.white70, fontSize: 12)),
            // Mining-pool payouts exist only where the coin has a mining
            // coinbase flow (ZMR); ZEC has no such address.
            if (_caps.miningCoinbase) ...[
              const Divider(height: 32),
              Row(
                mainAxisAlignment: MainAxisAlignment.center,
                children: [
                  const Icon(Icons.construction,
                      size: 14, color: Colors.white54),
                  const SizedBox(width: 6),
                  Flexible(
                    child: Text(
                      'Mining pool payouts use a different address. '
                      'Find it in Settings > Mining.',
                      textAlign: TextAlign.center,
                      style:
                          const TextStyle(color: Colors.white54, fontSize: 11),
                    ),
                  ),
                ],
              ),
            ],
          ]),
        ),
      ),
    );
  }
}

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../main.dart';
import '../services/address_rules.dart';
import '../services/coin_caps.dart';
import '../services/clipboard_guard.dart';
import '../services/reauth.dart';
import '../services/wallet_service.dart';

class SendScreen extends StatefulWidget {
  const SendScreen({super.key});

  @override
  State<SendScreen> createState() => _SendScreenState();
}

class _SendScreenState extends State<SendScreen> {
  final _to = TextEditingController();
  final _amount = TextEditingController();
  final _memo = TextEditingController();
  String _result = '';
  bool _busy = false;

  /// The open wallet's coin ('zecnero' | 'zcash') and network ('mainnet' |
  /// 'testnet'), for the coin-aware address fast-fail. Loaded once on open;
  /// the wallet's decode on preview is still the authority.
  String _coin = 'zecnero';
  String _network = 'mainnet';

  @override
  void initState() {
    super.initState();
    _loadWalletCoin();
  }

  Future<void> _loadWalletCoin() async {
    try {
      final c = await WalletService.coin();
      final n = await WalletService.network();
      if (mounted) {
        setState(() {
          _coin = c;
          _network = n;
          _coinLoaded = true;
        });
      }
    } catch (_) {
      // No wallet open, or it cannot be read: leave _coinLoaded false so the
      // send flow reads the coin again instead of trusting the fallback.
    }
  }

  /// True once [_loadWalletCoin] has run, whether or not it could read a coin.
  /// Until then [_coin] is the fallback default ('zecnero'), NOT the open
  /// wallet's coin — the flow must never decide "the coin is Zecnero" on that.
  bool _coinLoaded = false;

  /// The coin the flow should use: the cached coin only once a real read
  /// succeeded, otherwise a fresh read of the open wallet. Returns null when no
  /// wallet is open — the flow then lets the wallet's own decode be the
  /// authority instead of applying the Zecnero address rules to it by fallback.
  Future<String?> _currentCoin() async {
    if (_coinLoaded) return _coin;
    try {
      final c = await WalletService.coin();
      if (mounted) setState(() => _coinLoaded = true);
      return c;
    } catch (_) {
      return null;
    }
  }

  /// The ticker for the amount label, or null while the coin is not known yet.
  /// Showing the fallback ('ZMR') before the wallet's coin is read makes a ZEC
  /// wallet briefly look like a Zecnero wallet; the label simply omits the unit
  /// until the read lands.
  String? get _ticker => _coinLoaded ? CoinCaps.of(_coin).ticker : null;

  /// Set from the moment Send is pressed until the whole flow ends. A second
  /// press cannot open a second confirmation or start a second broadcast.
  bool _flowActive = false;

  @override
  void dispose() {
    _to.dispose();
    _amount.dispose();
    _memo.dispose();
    super.dispose();
  }

  Future<void> _paste() async {
    final d = await Clipboard.getData('text/plain');
    final text = d?.text?.trim() ?? '';
    if (text.isEmpty) {
      _warn('Clipboard is empty.');
      return;
    }
    if (ClipboardGuard.hasActiveCopy() &&
        !ClipboardGuard.matchesLastCopied(text)) {
      _warn('Warning: clipboard contents differ from your last copied '
          'address. Malware may have swapped it. Check before sending.');
    }
    if (!mounted) return;
    setState(() => _to.text = text);
  }

  Future<void> _sendMax() async {
    final to = _to.text.trim();
    if (to.isEmpty) {
      _warn('Enter the recipient first, so the fee can be worked out.');
      return;
    }
    try {
      final p = await WalletService.previewSendMax(
        to: to,
        memo: _memo.text.trim().isEmpty ? null : _memo.text.trim(),
      );
      if (!mounted) return;
      setState(() => _amount.text = p.maxAmount);
      _warn('Max amount set (spendable minus the fee).');
    } catch (e) {
      _warn('Could not work out the max amount: $e');
    }
  }

  void _warn(String msg) {
    if (!mounted) return;
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(content: Text(msg), duration: const Duration(seconds: 5)),
    );
  }

  /// The Send button. A press is ignored while a send is already in progress.
  Future<void> _confirmSend() async {
    if (_flowActive || _busy) return;
    setState(() => _flowActive = true);
    try {
      await _runConfirmFlow();
    } finally {
      if (mounted) setState(() => _flowActive = false);
    }
  }

  Future<void> _runConfirmFlow() async {
    // Resolve the open wallet's coin first: the coin-aware rules must not run
    // on the fallback default, or a ZEC wallet would be judged by Zecnero's
    // rules and told its own addresses are not Zecnero addresses.
    final String? read = await _currentCoin();
    var network = _network;
    try {
      network = await WalletService.network();
    } catch (_) {
      // keep the cached network
    }
    final String coin;
    if (read == null) {
      // No coin could be read (no wallet open): do NOT apply any coin's
      // address rules. The wallet's own decode on preview is the authority and
      // will refuse a bad address with the right coin's message.
      coin = _coin;
    } else {
      coin = read;
      if (mounted && coin != _coin) {
        setState(() => _coin = coin);
      }
    }
    final to = _to.text.trim();
    final amount = _amount.text.trim();
    final memo = _memo.text.trim();

    final refused = refusedReasonForAddress(to, coin: coin, network: network);
    if (refused != null) {
      _warn(refused);
      return;
    }
    if (amount.isEmpty) {
      _warn('Enter an amount first.');
      return;
    }

    final block = await WalletService.killswitchBlocked();
    if (block != null) {
      _warn(block);
      return;
    }

    final ticker = CoinCaps.of(coin).ticker;
    String feeText;
    String previewId;
    try {
      final p = await WalletService.previewSend(
        to: to,
        amount: amount,
        memo: memo.isEmpty ? null : memo,
      );
      previewId = p.id;
      feeText = '${p.fee} $ticker'
          '${p.inputs > 0 ? '  (${p.inputs} input${p.inputs == 1 ? '' : 's'})' : ''}'
          '${p.isSweep ? '  [sweep]' : ''}';
    } catch (e) {
      _warn('Preview failed: $e');
      return;
    }
    if (!mounted) return;

    final ok = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: const Text('Confirm send'),
        content: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              const Text('To',
                  style: TextStyle(color: Colors.white70, fontSize: 12)),
              const SizedBox(height: 4),
              SelectableText(
                to,
                style: const TextStyle(fontSize: 12, fontFamily: 'monospace'),
              ),
              const SizedBox(height: 4),
              const Text(
                'Check every character against the recipient before you confirm.',
                style: TextStyle(color: Colors.white54, fontSize: 11),
              ),
              const SizedBox(height: 12),
              Text('Amount: $amount $ticker'),
              const SizedBox(height: 8),
              Text('Fee: $feeText'),
              if (memo.isNotEmpty) ...[
                const SizedBox(height: 8),
                Text('Memo: $memo'),
              ],
              const SizedBox(height: 12),
              Text(
                isTransparentDestination(to, coin: coin)
                    ? 'This payment is transparent and public. Anyone can see '
                        'the sender, the recipient and the amount on the '
                        'ledger. Once it is broadcast it cannot be cancelled '
                        'or reversed.'
                    : 'This payment is shielded. Once it is broadcast it cannot '
                        'be cancelled or reversed.',
                style: const TextStyle(color: Colors.white70, fontSize: 12),
              ),
            ],
          ),
        ),
        actions: [
          TextButton(
              onPressed: () => Navigator.pop(ctx, false),
              child: const Text('Cancel')),
          FilledButton(
              onPressed: () => Navigator.pop(ctx, true),
              child: const Text('Send now')),
        ],
      ),
    );
    if (ok != true || !mounted) return;

    final authorised =
        await SendAuth.confirm(context, amount: amount, recipient: to);
    if (!mounted) return;
    if (!authorised) {
      _warn('Send not authorised. Nothing was broadcast.');
      return;
    }
    await _send(previewId);
  }

  Future<void> _send(String previewId) async {
    setState(() {
      _busy = true;
      _result = 'Sending...';
    });
    String result;
    var sent = false;
    try {
      final o = await WalletService.send(previewId: previewId);
      if (o.outcome == 'unknown') {
        // The broadcast may or may not have reached the node. Do NOT retry:
        // the wallet keeps it for rebroadcast and a sync settles it.
        result = 'Outcome unknown — check History before retrying. '
            '(txid ${o.txid})';
        sent = true; // lock the form: a second press could pay twice
      } else {
        result = 'Sent: ${o.txid}';
        sent = true;
      }
    } on KillswitchException catch (e) {
      result = 'Not sent. ${e.message}';
    } catch (e) {
      result = 'Error: $e';
    }
    if (!mounted) return;
    setState(() {
      _busy = false;
      _result = result;
      if (sent) {
        // Clear the form, so a finished payment cannot be sent twice by accident.
        _to.clear();
        _amount.clear();
        _memo.clear();
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(title: const Text('Send')),
      body: SingleChildScrollView(
        padding: const EdgeInsets.all(20),
        child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          TextField(
            controller: _to,
            decoration: InputDecoration(
              labelText: 'To (unified address)',
              border: const OutlineInputBorder(),
              suffixIcon: IconButton(
                icon: const Icon(Icons.paste),
                onPressed: _paste,
                tooltip: 'Paste from clipboard',
              ),
            ),
          ),
          const SizedBox(height: 12),
          TextField(
            controller: _amount,
            keyboardType:
                const TextInputType.numberWithOptions(decimal: true),
            decoration: InputDecoration(
              labelText: _ticker == null ? 'Amount' : 'Amount ($_ticker)',
              border: const OutlineInputBorder(),
              suffixIcon: IconButton(
                icon: const Icon(Icons.bolt),
                tooltip: 'Send max',
                onPressed: _sendMax,
              ),
            ),
          ),
          const SizedBox(height: 12),
          TextField(
            controller: _memo,
            decoration: const InputDecoration(
                labelText: 'Memo (optional)', border: OutlineInputBorder()),
          ),
          const SizedBox(height: 20),
          if (_busy)
            const Center(child: CircularProgressIndicator())
          else
            FilledButton(
              onPressed: _flowActive ? null : _confirmSend,
              child: const Text('Send'),
            ),
          const SizedBox(height: 20),
          Container(
            padding: const EdgeInsets.all(16),
            decoration: BoxDecoration(
                color: kCard, borderRadius: BorderRadius.circular(12)),
            child: Text(_result.isEmpty ? 'No send yet.' : _result),
          ),
        ]),
      ),
    );
  }
}
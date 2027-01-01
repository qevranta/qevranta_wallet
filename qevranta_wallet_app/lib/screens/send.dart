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
  bool _maxBusy = false;
  bool _usePq = false;
  bool _pqAvailable = false;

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
      final pq = const bool.fromEnvironment('PQ_RECEIVE_PREVIEW') &&
          c == 'zcash' && n == 'testnet' &&
          await WalletService.pqReceiveAvailable();
      if (mounted) {
        setState(() {
          _coin = c;
          _network = n;
          _pqAvailable = pq;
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
  /// wallet is open — the flow then stops rather than applying any coin's
  /// address rules or ticker by fallback.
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

  /// Local checks before the node is asked: a plain positive decimal with at most 8 places.
  String? _amountError(String s) {
    if (!RegExp(r'^(\d+|\d*\.\d+)$').hasMatch(s)) {
      return 'Enter the amount as a number, like 1.5.';
    }
    final places = s.contains('.') ? s.split('.').last.length : 0;
    if (places > 8) return 'At most 8 decimal places.';
    if ((double.tryParse(s) ?? 0) <= 0) return 'The amount must be more than zero.';
    return null;
  }

  Future<void> _sendMax() async {
    if (_maxBusy) return;
    final to = _to.text.trim();
    if (to.isEmpty) {
      _warn('Enter the recipient first, so the fee can be worked out.');
      return;
    }
    setState(() => _maxBusy = true);
    try {
      final p = await WalletService.previewSendMax(
        to: to,
        memo: _memo.text.trim().isEmpty ? null : _memo.text.trim(),
      );
      if (!mounted) return;
      setState(() {
        _amount.text = p.maxAmount;
        _result = '';
      });
      _warn('Max amount set (spendable minus the fee).');
    } catch (e) {
      // Shown under the form as well as in the snackbar, so it stays after the snackbar goes.
      final msg = 'Could not work out the max amount: $e';
      if (mounted) setState(() => _result = msg);
      _warn(msg);
    } finally {
      if (mounted) setState(() => _maxBusy = false);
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
    if (read == null) {
      // No coin could be read (no wallet open): do NOT apply any coin's
      // address rules or ticker by fallback. Stop here.
      _warn('No wallet is open.');
      return;
    }
    final coin = read;
    if (mounted && coin != _coin) {
      setState(() => _coin = coin);
    }
    var network = _network;
    try {
      network = await WalletService.network();
    } catch (_) {
      // keep the cached network
    }
    final to = _to.text.trim();
    final amount = _amount.text.trim();
    final pq = _usePq;
    final memo = pq ? '' : _memo.text.trim();

    final refused = pq && !isTransparentDestination(to, coin: coin)
        ? 'Enter a Zcash testnet transparent address (tm or t2).'
        : refusedReasonForAddress(to, coin: coin, network: network);
    if (refused != null) {
      _warn(refused);
      return;
    }
    if (amount.isEmpty) {
      _warn('Enter an amount first.');
      return;
    }
    final amountError = _amountError(amount);
    if (amountError != null) {
      _warn(amountError);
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
    String shownAmount;
    try {
      final p = pq
          ? await WalletService.previewSendPq(to: to, amount: amount)
          : await WalletService.previewSend(
              to: to,
              amount: amount,
              memo: memo.isEmpty ? null : memo,
            );
      previewId = p.id;
      shownAmount = p.amount;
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
        title: Text(pq ? 'Confirm experimental PQ send' : 'Confirm send'),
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
              Text('Amount: $shownAmount $ticker'),
              const SizedBox(height: 8),
              Text('Fee: $feeText'),
              if (pq) ...[
                const SizedBox(height: 8),
                const Text('Testnet only. The recipient output and any change '
                    'are public and are not post-quantum protected.'),
              ],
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
        await SendAuth.confirm(context, amount: amount, ticker: ticker, recipient: to);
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
          if (_pqAvailable)
            SwitchListTile(
              title: const Text('Spend PQ funds (experimental)'),
              subtitle: const Text('Zcash testnet only. Sends to a transparent address.'),
              value: _usePq,
              onChanged: _busy || _maxBusy || _flowActive
                  ? null
                  : (value) => setState(() => _usePq = value),
            ),
          TextField(
            controller: _to,
            decoration: InputDecoration(
              labelText: _usePq ? 'To (testnet transparent address)' : 'To (unified address)',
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
              suffixIcon: _usePq ? null : IconButton(
                icon: _maxBusy
                    ? const SizedBox(
                        width: 20,
                        height: 20,
                        child: CircularProgressIndicator(strokeWidth: 2),
                      )
                    : const Icon(Icons.bolt),
                tooltip: 'Send max',
                onPressed: _maxBusy ? null : _sendMax,
              ),
            ),
          ),
          const SizedBox(height: 12),
          if (!_usePq)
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
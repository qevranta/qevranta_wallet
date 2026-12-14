import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../main.dart';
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

  /// Checks that need no network. Zecnero's consensus refuses transparent and
  /// Sapling payments on mainnet, so those addresses can never be paid. Whether a
  /// unified address belongs to this network is checked by the wallet on preview.
  String? _refusedReason(String to) {
    final a = to.trim();
    if (a.isEmpty) return 'Enter a recipient address.';
    final lower = a.toLowerCase();
    if (lower.startsWith('ntestsapling') || lower.startsWith('ns')) {
      return 'Sapling addresses cannot receive payments on Zecnero. Use a unified address.';
    }
    if (a.startsWith('N') || lower.startsWith('nm') || lower.startsWith('n2')) {
      return 'Transparent addresses cannot receive payments on Zecnero. Use a unified address.';
    }
    if (!lower.startsWith('nu')) {
      return 'That is not a Zecnero unified address. Unified addresses start with nu1 (mainnet) or nutest1 (testnet).';
    }
    return null;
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
    try {
      final s = await WalletService.spendable();
      if (!mounted) return;
      setState(() => _amount.text = s);
      _warn('Max spendable set. The fee will be deducted on the preview.');
    } catch (e) {
      _warn('Could not read balance: $e');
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
    final to = _to.text.trim();
    final amount = _amount.text.trim();
    final memo = _memo.text.trim();

    final refused = _refusedReason(to);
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

    String feeText;
    try {
      final p = await WalletService.previewSend(
        to: to,
        amountZmr: amount,
        memo: memo.isEmpty ? null : memo,
      );
      feeText = '${p.feeZmr} ZMR  (${p.inputs} input${p.inputs == 1 ? '' : 's'})'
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
              Text('Amount: $amount ZMR'),
              const SizedBox(height: 8),
              Text('Fee: $feeText'),
              if (memo.isNotEmpty) ...[
                const SizedBox(height: 8),
                Text('Memo: $memo'),
              ],
              const SizedBox(height: 12),
              const Text(
                'This payment is shielded. Once it is broadcast it cannot be cancelled or reversed.',
                style: TextStyle(color: Colors.white70, fontSize: 12),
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

    final authorised = await SendAuth.confirm(context, amountZmr: amount);
    if (!mounted) return;
    if (!authorised) {
      _warn('Send not authorised. Nothing was broadcast.');
      return;
    }
    await _send();
  }

  Future<void> _send() async {
    setState(() {
      _busy = true;
      _result = 'Sending...';
    });
    String result;
    var sent = false;
    try {
      final txid = await WalletService.send(
        to: _to.text.trim(),
        amountZmr: _amount.text.trim(),
        memo: _memo.text.trim().isEmpty ? null : _memo.text.trim(),
      );
      result = 'Sent: $txid';
      sent = true;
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
              labelText: 'Amount (ZMR)',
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
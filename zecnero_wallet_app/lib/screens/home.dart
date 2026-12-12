import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../main.dart';
import '../services/security.dart';
import '../services/wallet_service.dart';
import '../services/wallet_store.dart';
import '../src/rust/api/simple.dart' show TxHistoryEntry;
import '../widgets/brand.dart';
import '../widgets/reveal.dart';
import '../widgets/tor_status.dart';
import 'receive.dart';
import 'send.dart';
import 'settings.dart';

class HomeScreen extends StatefulWidget {
  const HomeScreen({super.key});

  @override
  State<HomeScreen> createState() => _HomeScreenState();
}

class _HomeScreenState extends State<HomeScreen> {
  String _address = '';
  String _balanceTotal = '';
  String _balanceDetail = '';
  String _progress = '';
  String _status = 'Tap "Sync" to load your balance.';
  bool _busy = false;
  bool _balanceHidden = false;
  Timer? _poll;
  Timer? _torPoll;
  TorSummary? _tor;
  List<TxHistoryEntry> _history = [];

  @override
  void initState() {
    super.initState();
    // The balance is shown here: keep it out of screenshots and the recents preview.
    ScreenSecurity.enable();
    _refreshTor();
    _torPoll = Timer.periodic(const Duration(seconds: 3), (_) => _refreshTor());
  }

  @override
  void dispose() {
    ScreenSecurity.disable();
    _poll?.cancel();
    _torPoll?.cancel();
    super.dispose();
  }

  Future<void> _refreshTor() async {
    final s = await WalletService.torSummary();
    if (mounted) setState(() => _tor = s);
  }

  Future<void> _openSettings() async {
    await Navigator.push(
        context, MaterialPageRoute(builder: (_) => const SettingsScreen()));
    await _refreshTor();
  }

  /// Receive and Send must be photographable and shareable (QR codes), so
  /// protection is lifted while they are open and restored on return.
  Future<void> _openExempt(Widget page) => ScreenSecurity.exempt(() =>
      Navigator.push(context, MaterialPageRoute(builder: (_) => page)));

  void _startPolling() {
    _poll?.cancel();
    _poll = Timer.periodic(const Duration(seconds: 2), (_) async {
      try {
        final p = await WalletService.scanProgress();
        if (mounted) {
          final pct = p.target > 0
              ? ((p.scanned * 100) ~/ p.target).clamp(0, 100)
              : 0;
          setState(() => _progress =
              'Scanning block ${p.scanned} of ${p.target} ($pct%)');
        }
      } catch (e) {
        if (mounted && e.toString().contains('syncing')) {
          setState(() => _progress =
              'Syncing... (scanning blocks - first catch-up can take a while)');
        }
      }
    });
  }

  Future<void> _sync() async {
    final block = await WalletService.killswitchBlocked();
    if (block != null) {
      // Tor that stopped or failed is started again here, so the user is not
      // left stuck on a dead state.
      final restarted = await WalletService.restartTorIfDown();
      if (mounted) {
        setState(() => _status = restarted
            ? 'Tor was not running, so it is starting again. Press Sync once it connects.'
            : block);
      }
      await _refreshTor();
      return;
    }

    setState(() {
      _busy = true;
      _progress = '';
      _status = 'Connecting to node...';
    });
    _startPolling();
    try {
      final bal = await WalletService.syncAndBalance();
      final addr = await WalletService.unifiedAddress();
      final hist = await WalletService.history(limit: 50);
      if (!mounted) return;
      setState(() {
        _balanceTotal = '${bal.totalZmr} ZMR';
        _balanceDetail = 'Spendable: ${bal.spendableZmr} ZMR\n'
            'Orchard: ${bal.orchardZmr} ZMR\n'
            'Shieldable (coinbase): ${bal.coinbaseShieldOnlyZmr} ZMR\n'
            'Maturing: ${bal.immatureZmr} ZMR\n'
            'Tip: ${bal.tipHeight}';
        _address = addr;
        _history = hist;
        _status = 'Synced.';
      });
      try {
        final st = await WalletService.syncState();
        if (!mounted) return;
        final scanned = st.scannedHeight ?? 0;
        final tip = st.nodeTip ?? scanned;
        setState(() {
          if (st.caughtUp) {
            _status = 'Connected. Synced at block $tip.';
          } else {
            _status = 'Connected. Syncing block $scanned of $tip '
                '(${st.progressPct}%).';
          }
        });
      } catch (_) {}
      await _autoShieldIfNeeded();
    } on KillswitchException catch (e) {
      if (mounted) setState(() => _status = e.message);
    } catch (e) {
      if (mounted) setState(() => _status = 'Error: $e');
    } finally {
      if (mounted) {
        setState(() => _busy = false);
        _poll?.cancel();
      }
      await _refreshTor();
    }
  }

  String _fmtHist(TxHistoryEntry h) {
    final parts = <String>[];
    parts.add('${h.confirmations} confs');
    final hh = h.height;
    if (hh != null) parts.add('block $hh');
    final fee = h.feeZmr;
    if (fee != null) parts.add('fee $fee');
    if (h.memos.isNotEmpty) parts.add('memo: ${h.memos.first}');
    final t = h.time;
    if (t != null) {
      final d = DateTime.fromMillisecondsSinceEpoch(t * 1000).toLocal();
      parts.add(
          '${d.year}-${d.month.toString().padLeft(2, '0')}-${d.day.toString().padLeft(2, '0')}');
    }
    return parts.join('  |  ');
  }

  Future<void> _autoShieldIfNeeded() async {
    if (!AutoShieldStore.load().enabled) return;
    try {
      await WalletService.shield();
      if (mounted) setState(() => _status = 'Shielded coinbase. Synced.');
    } on KillswitchException catch (e) {
      if (mounted) setState(() => _status = 'Auto-shield paused. ${e.message}');
    } catch (_) {
      // Nothing to shield is the normal case, so it is not reported.
    }
  }

  Future<void> _shield() async {
    setState(() => _busy = true);
    try {
      await WalletService.shield();
      if (mounted) setState(() => _status = 'Shielded.');
    } on KillswitchException catch (e) {
      if (mounted) setState(() => _status = 'Not shielded. ${e.message}');
    } catch (e) {
      if (mounted) setState(() => _status = 'Nothing to shield: $e');
    } finally {
      if (mounted) setState(() => _busy = false);
      await _refreshTor();
    }
  }

  Future<void> _lock() async {
    try {
      await WalletService.close();
    } catch (_) {}
    if (mounted) {
      Navigator.of(context).popUntil((r) => r.isFirst);
    }
  }

  @override
  Widget build(BuildContext context) {
    final t = _tor;
    final blocked = t != null &&
        (t.state == TorState.blocked || t.state == TorState.error);

    return Scaffold(
      appBar: AppBar(
        title: const Text('Qevranta Wallet'),
        actions: [
          IconButton(
            icon: const Icon(Icons.settings),
            tooltip: 'Settings',
            onPressed: _openSettings,
          ),
          IconButton(
            icon: const Icon(Icons.qr_code),
            tooltip: 'Receive',
            onPressed: () => _openExempt(const ReceiveScreen()),
          ),
          IconButton(
            icon: const Icon(Icons.send),
            tooltip: 'Send',
            onPressed: () => _openExempt(const SendScreen()),
          ),
          IconButton(
            icon: const Icon(Icons.lock_outline),
            tooltip: 'Lock wallet',
            onPressed: _lock,
          ),
        ],
      ),
      body: SingleChildScrollView(
        padding: const EdgeInsets.all(20),
        child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          Row(children: [TorStatusPill(summary: t)]),
          if (t != null && blocked) ...[
            const SizedBox(height: 12),
            TorBanner(summary: t, onOpenSettings: _openSettings),
          ],
          const SizedBox(height: 16),
          if (_busy)
            const Center(child: CircularProgressIndicator())
          else ...[
            FilledButton(onPressed: _sync, child: const Text('Sync')),
            const SizedBox(height: 12),
            FilledButton(onPressed: _shield, child: const Text('Shield coinbase')),
          ],
          if (_progress.isNotEmpty) ...[
            const SizedBox(height: 12),
            Text(_progress, style: const TextStyle(color: Colors.white54)),
          ],
          const SizedBox(height: 24),
          Container(
            padding: const EdgeInsets.all(16),
            decoration: BoxDecoration(
                color: kCard, borderRadius: BorderRadius.circular(12)),
            child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
              const Text('Status',
                  style: TextStyle(color: Colors.white70, fontSize: 12)),
              const SizedBox(height: 6),
              Text(_status),
              if (_balanceTotal.isNotEmpty) ...[
                const SizedBox(height: 16),
                const Text('Balance',
                    style: TextStyle(color: Colors.white70, fontSize: 12)),
                const SizedBox(height: 8),
                GestureDetector(
                  onTap: () => setState(() => _balanceHidden = !_balanceHidden),
                  child: Row(
                    crossAxisAlignment: CrossAxisAlignment.center,
                    children: [
                      const ZmrCoin(size: 32),
                      const SizedBox(width: 12),
                      Expanded(
                        child: _balanceHidden
                            ? const Text(
                                '...... (tap to reveal)',
                                style: TextStyle(
                                    fontSize: 18, fontWeight: FontWeight.bold),
                              )
                            : Column(
                                crossAxisAlignment: CrossAxisAlignment.start,
                                children: [
                                  Text(
                                    _balanceTotal,
                                    style: const TextStyle(
                                        fontSize: 18,
                                        fontWeight: FontWeight.bold),
                                  ),
                                  const SizedBox(height: 6),
                                  Text(
                                    _balanceDetail,
                                    style: const TextStyle(
                                        fontSize: 12, color: Colors.white70),
                                  ),
                                ],
                              ),
                      ),
                    ],
                  ),
                ),
              ],
              if (_address.isNotEmpty) ...[
                const SizedBox(height: 16),
                const Text('Unified address',
                    style: TextStyle(color: Colors.white70, fontSize: 12)),
                const SizedBox(height: 6),
                RevealText(data: _address),
              ],
            ]),
          ),
          if (_history.isNotEmpty) ...[
            const SizedBox(height: 24),
            const Text('Recent activity',
                style: TextStyle(color: Colors.white70, fontSize: 12)),
            const SizedBox(height: 8),
            ..._history.take(10).map((h) {
              final outgoing = h.netZmr.startsWith('-');
              return ListTile(
                dense: true,
                contentPadding: EdgeInsets.zero,
                leading: Icon(
                  outgoing ? Icons.call_made : Icons.call_received,
                  color: outgoing ? Colors.orangeAccent : Colors.greenAccent,
                  size: 18,
                ),
                title: Text(
                  '${h.netZmr.startsWith('-') ? '' : '+'}${h.netZmr} ZMR',
                  style: const TextStyle(fontSize: 13),
                ),
                subtitle: Text(_fmtHist(h),
                    style: const TextStyle(fontSize: 11, color: Colors.white54)),
              );
            }),
          ],
          const SizedBox(height: 32),
          const BrandNotice(),
        ]),
      ),
    );
  }
}
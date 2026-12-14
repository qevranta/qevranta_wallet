import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../main.dart';
import '../services/security.dart';
import '../services/wallet_service.dart';
import '../services/wallet_store.dart';
import '../src/rust/api/simple.dart' show TxHistoryEntry, WalletBalance;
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
  String _progress = '';
  String _status = 'Tap "Sync" to load your balance.';
  bool _busy = false;
  bool _balanceHidden = false;
  WalletBalance? _bal;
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
    _refreshLocal();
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

  /// Reads the balance the wallet already holds. No network, so it is safe at any
  /// time. Keeps what is on screen if the wallet is busy or closed.
  Future<void> _refreshLocal() async {
    try {
      final b = await WalletService.localBalance();
      if (mounted) setState(() => _bal = b);
    } catch (_) {}
  }

  Future<void> _openSettings() async {
    await Navigator.push(
        context, MaterialPageRoute(builder: (_) => const SettingsScreen()));
    await _refreshTor();
  }

  /// Receive and Send must be photographable and shareable (QR codes), so
  /// protection is lifted while they are open and restored on return. The balance
  /// is refreshed on return, since a send changes it.
  Future<void> _openExempt(Widget page) async {
    await ScreenSecurity.exempt(() =>
        Navigator.push(context, MaterialPageRoute(builder: (_) => page)));
    await _refreshLocal();
  }

  void _startPolling() {
    _poll?.cancel();
    _poll = Timer.periodic(const Duration(seconds: 2), (_) async {
      try {
        final p = await WalletService.scanProgress();
        if (mounted) {
          final pct = p.target > 0
              ? ((p.scanned * 100) ~/ p.target).clamp(0, 100)
              : 0;
          setState(() {
            _progress =
                'Scanning block ${p.scanned} of ${p.target} ($pct%)';
            // The node is answering and blocks are flowing: the initial
            // "Connecting to node..." label is stale once scanning starts.
            if (p.target > 0 &&
                _status.startsWith('Connecting')) {
              _status = 'Connected. Syncing...';
            }
          });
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
        _bal = bal;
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
      await _refreshLocal();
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
      await _refreshLocal();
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

  String _amount(String zmr, bool hidden) => hidden ? '••••••' : zmr;

  Widget _balanceRow(String label, String value, String note) {
    return Padding(
      padding: const EdgeInsets.only(bottom: 10),
      child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Expanded(
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Text(label, style: const TextStyle(fontSize: 13)),
            Text(note, style: const TextStyle(color: Colors.white54, fontSize: 11)),
          ]),
        ),
        const SizedBox(width: 8),
        Text('$value ZMR',
            style: const TextStyle(fontSize: 13, fontWeight: FontWeight.w600)),
      ]),
    );
  }

  Widget _balanceCard(WalletBalance b) {
    final hidden = _balanceHidden;
    final frozen = double.tryParse(b.saplingFrozenZmr) ?? 0;
    return GestureDetector(
      onTap: () => setState(() => _balanceHidden = !_balanceHidden),
      child: Container(
        padding: const EdgeInsets.all(16),
        decoration: BoxDecoration(
            color: kCard, borderRadius: BorderRadius.circular(12)),
        child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          const Text('Balance',
              style: TextStyle(color: Colors.white70, fontSize: 12)),
          const SizedBox(height: 10),
          Row(children: [
            const ZmrCoin(size: 32),
            const SizedBox(width: 12),
            Expanded(
              child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                Text('${_amount(b.spendableZmr, hidden)} ZMR',
                    style: const TextStyle(
                        fontSize: 22, fontWeight: FontWeight.bold)),
                const Text('Spendable now',
                    style: TextStyle(color: Colors.white54, fontSize: 11)),
              ]),
            ),
          ]),
          const SizedBox(height: 16),
          _balanceRow(
              'Pending',
              _amount(b.pendingZmr, hidden),
              'Change from your sends, not yet confirmed. Incoming payments appear once confirmed.'),
          _balanceRow('Maturing', _amount(b.maturingZmr, hidden),
              'Mined coins under 100 confirmations.'),
          _balanceRow('Shieldable', _amount(b.shieldableZmr, hidden),
              'Mature mined coins. Shield them to spend.'),
          if (frozen > 0) ...[
            const SizedBox(height: 4),
            Container(
              padding: const EdgeInsets.all(10),
              decoration: BoxDecoration(
                color: Colors.orangeAccent.withValues(alpha: 0.12),
                borderRadius: BorderRadius.circular(8),
                border: Border.all(color: Colors.orangeAccent),
              ),
              child: Text(
                '${_amount(b.saplingFrozenZmr, hidden)} ZMR in Sapling notes can no longer be spent on this network. Testnet coins only.',
                style: const TextStyle(fontSize: 11),
              ),
            ),
          ],
          const SizedBox(height: 12),
          Text(
            'As of block ${b.tipHeight}. Tap to ${hidden ? 'reveal' : 'hide'}.',
            style: const TextStyle(color: Colors.white54, fontSize: 11),
          ),
        ]),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final t = _tor;
    final blocked = t != null &&
        (t.state == TorState.blocked || t.state == TorState.error);
    final bal = _bal;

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
          if (bal != null)
            _balanceCard(bal)
          else
            const Text('No balance yet. Press Sync to load it.',
                style: TextStyle(color: Colors.white54, fontSize: 12)),
          const SizedBox(height: 16),
          Container(
            padding: const EdgeInsets.all(16),
            decoration: BoxDecoration(
                color: kCard, borderRadius: BorderRadius.circular(12)),
            child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
              const Text('Status',
                  style: TextStyle(color: Colors.white70, fontSize: 12)),
              const SizedBox(height: 6),
              Text(_status),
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
import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../main.dart';
import '../services/coin_caps.dart';
import '../services/security.dart';
import '../services/wallet_service.dart';
import '../services/wallet_store.dart';
import '../src/rust/api/simple.dart'
    show PendingIncomingView, TxHistoryEntry, WalletBalance;
import '../widgets/brand.dart';
import '../widgets/reveal.dart';
import '../widgets/tor_status.dart';
import 'receive.dart';
import 'send.dart';
import 'settings.dart';
import 'swap.dart';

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

  /// Payments still in the mempool, from the indexer. Shown as unconfirmed and never added to
  /// the balance: an unmined transaction can still be replaced or dropped.
  List<PendingIncomingView> _pending = [];

  /// The open wallet's coin ('zecnero' | 'zcash'), for the ticker, the coin
  /// mark and the ZMR-only rows (mining/shield features do not exist for ZEC).
  String _coin = kDefaultCoin;

  /// False until the open wallet's coin has been read. Coin-specific UI (the mark,
  /// the notice) waits for it, so a ZEC wallet never flashes ZMR screens.
  bool _coinLoaded = false;

  @override
  void initState() {
    super.initState();
    // The balance is shown here: keep it out of screenshots and the recents preview.
    ScreenSecurity.enable();
    _refreshTor();
    _refreshLocal();
    _loadCoin();
    _torPoll = Timer.periodic(const Duration(seconds: 3), (_) => _refreshTor());
  }

  Future<void> _loadCoin() async {
    try {
      final c = await WalletService.coin();
      if (mounted) {
        setState(() {
          _coin = c;
          _coinLoaded = true;
        });
      }
    } catch (_) {
      // No wallet open, or it cannot be read: keep the original-coin default.
    }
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

  /// Receive must be photographable and shareable (QR code), so protection
  /// is lifted while it is open and restored on return. Send shows the
  /// recipient, amount and memo and has no QR or share feature, so it does
  /// NOT get the exemption - it stays screenshot-protected like Home.
  /// The balance is refreshed on return, since a send changes it.
  Future<void> _openExempt(Widget page) async {
    await ScreenSecurity.exempt(() =>
        Navigator.push(context, MaterialPageRoute(builder: (_) => page)));
    await _refreshLocal();
  }

  Future<void> _openSend() async {
    await Navigator.push(
        context, MaterialPageRoute(builder: (_) => const SendScreen()));
    await _refreshLocal();
  }

  Future<void> _openSwap() async {
    await Navigator.push(
        context, MaterialPageRoute(builder: (_) => const SwapScreen()));
    await _refreshLocal();
  }

  void _startPolling() {
    _poll?.cancel();
    _poll = Timer.periodic(const Duration(seconds: 2), (_) async {
      try {
        final p = await WalletService.scanProgress();
        // Compact blocks come from the indexer, full blocks from the node. Read per tick, so
        // the label follows a source change without a restart.
        final viaIndexer = await WalletService.syncIndexerOn();
        if (mounted && _busy) {
          final pct = p.target > 0
              ? ((p.scanned * 100) ~/ p.target).clamp(0, 100)
              : 0;
          setState(() {
            _progress = viaIndexer
                ? 'Scanning compact block ${p.scanned} of ${p.target} ($pct%)'
                : 'Scanning block ${p.scanned} of ${p.target} ($pct%)';
            // The node is answering and blocks are flowing: the initial
            // "Connecting to node..." label is stale once scanning starts.
            if (p.target > 0 &&
                _status.startsWith('Connecting')) {
              _status = 'Connected. Syncing...';
            }
          });
        }
      } on SyncReconnectingException {
        if (mounted && _busy) {
          setState(() => _progress = 'Reconnecting to node over Tor…');
        }
      } on ScanBusyException {
        if (mounted && _busy) {
          setState(() => _progress =
              'Syncing... (scanning blocks - first catch-up can take a while)');
        }
      } catch (_) {
        // Other poll errors are not shown: the next tick tries again.
      }
    });
  }

  Future<void> _sync() async {
    final block = await WalletService.killswitchBlocked();
    if (!mounted) return;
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
      // Only the indexer can say: with the node as the source this is an empty list, and
      // the card does not show. Read after the sync, never on a plain screen build: it
      // holds the stream open for a few seconds.
      await _refreshPending();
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

  /// One history row's details. When the balance is hidden, the fee and the memo (which can
  /// state amounts) are left out too.
  String _fmtHist(TxHistoryEntry h, bool hidden) {
    final parts = <String>[];
    parts.add('${h.confirmations} confs');
    final hh = h.height;
    if (hh != null) parts.add('block $hh');
    final fee = h.fee;
    if (fee != null && !hidden) parts.add('fee $fee');
    if (h.memos.isNotEmpty && !hidden) {
      // Memo text is sender-supplied and can be arbitrarily long: truncate
      // it and label its origin, so the history row stays readable and it is
      // never mistaken for something this wallet produced.
      final memo = h.memos.first;
      final clipped = memo.length > 40
          ? '${memo.substring(0, 40)}...'
          : memo.replaceAll('\n', ' ');
      parts.add('memo (from sender): $clipped');
    }
    final t = h.time;
    if (t != null) {
      final d = DateTime.fromMillisecondsSinceEpoch(t * 1000).toLocal();
      parts.add(
          '${d.year}-${d.month.toString().padLeft(2, '0')}-${d.day.toString().padLeft(2, '0')}');
    }
    return parts.join('  |  ');
  }

  /// Auto-shield moves mined coinbase, so it runs only for a coin with mining payouts
  /// (ZMR). ZEC's transparent funds are shielded by hand, and Monero has no shielding.
  Future<void> _autoShieldIfNeeded() async {
    if (!_isZmr || !AutoShieldStore.load().enabled) return;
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
      if (mounted) setState(() => _status = 'Shield failed: $e');
    } finally {
      if (mounted) setState(() => _busy = false);
      await _refreshLocal();
      await _refreshTor();
    }
  }

  /// Moves the spendable balance outside Ironwood (Orchard, Sapling, transparent)
  /// into the wallet's own Ironwood address.
  Future<void> _shieldToIronwood() async {
    setState(() => _busy = true);
    try {
      await WalletService.shieldToIronwood();
      if (mounted) setState(() => _status = 'Moved to Ironwood.');
    } on KillswitchException catch (e) {
      if (mounted) setState(() => _status = 'Not shielded. ${e.message}');
    } catch (e) {
      if (mounted) setState(() => _status = 'Shield failed: $e');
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

  /// The open wallet's coin capabilities; screens ask these instead of
  /// comparing the coin id inline.
  CoinCaps get _caps => CoinCaps.of(_coin);

  /// The ticker for the open wallet's coin.
  String get _ticker => _caps.ticker;

  /// Whether the coin has a mining coinbase flow (mined coins to shield).
  bool get _isZmr => _caps.miningCoinbase;

  /// Whether the ZEC-style optional "Shield transparent funds" applies: the coin
  /// allows transparent payments (so transparent coins can just be sent) but
  /// the wallet still offers shielding them as a convenience.
  bool get _offersOptionalShield =>
      _caps.transparentPayments && !_caps.shieldRequired;

  /// Transparent coins the optional shield could move: the "shieldable" figure
  /// (mature transparent coins) plus maturing ones are not shieldable yet.
  bool _hasTransparentToShield(WalletBalance b) =>
      (double.tryParse(b.shieldable) ?? 0) > 0;

  /// Spendable balance outside the Ironwood pool: Orchard notes, Sapling notes and
  /// mature transparent coins. `spendable` already includes Ironwood, so it is not
  /// the source; the three pool/transparent figures are summed directly.
  bool _hasBalanceToShieldToIronwood(WalletBalance b) =>
      (double.tryParse(b.orchard) ?? 0) +
          (double.tryParse(b.sapling) ?? 0) +
          (double.tryParse(b.shieldable) ?? 0) >
      0;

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
        Text('$value $_ticker',
            style: const TextStyle(fontSize: 13, fontWeight: FontWeight.w600)),
      ]),
    );
  }

  Widget _balanceCard(WalletBalance b) {
    final hidden = _balanceHidden;
    final frozen = double.tryParse(b.saplingFrozen) ?? 0;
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
            _coinLoaded
                ? CoinMark(coin: _coin, size: 32)
                : const SizedBox(width: 32, height: 32),
            const SizedBox(width: 12),
            Expanded(
              child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                Text('${_amount(b.spendable, hidden)} $_ticker',
                    style: const TextStyle(
                        fontSize: 22, fontWeight: FontWeight.bold)),
                const Text('Spendable now',
                    style: TextStyle(color: Colors.white54, fontSize: 11)),
              ]),
            ),
          ]),
          const SizedBox(height: 16),
          // Pool totals (informational): the spendable figure above is the sum of
          // these. Pending stays one figure. Each row is shown only for a pool this
          // coin has (CoinCaps), so ZMR shows Sapling + Orchard and ZEC adds Ironwood.
          if (_caps.ironwood)
            _balanceRow('Ironwood pool', _amount(b.ironwood, hidden),
                'New shielded value lands here. Orchard spends move into it.'),
          if (_caps.orchard)
            _balanceRow('Orchard pool', _amount(b.orchard, hidden),
                _caps.ironwood
                    ? 'Spendable; new value goes to Ironwood from Nu6.3.'
                    : 'Shielded pool.'),
          if (_caps.sapling)
            _balanceRow(
                'Sapling pool', _amount(b.sapling, hidden), 'Shielded pool.'),
          _balanceRow(
              'Pending',
              _amount(b.pending, hidden),
              'Change from your sends, not yet confirmed. Incoming payments appear once confirmed.'),
          if (_caps.transparentPayments && (double.tryParse(b.pqReceived) ?? 0) > 0)
            _balanceRow('Post-quantum transparent (experimental)', _amount(b.pqReceived, hidden),
                'Confirmed funds, separate from the normal spendable balance.'),
          if (_isZmr) ...[
            // 100 is Zecnero's CoinbaseMaturity (spec A5.3), mirrored by
            // `COINBASE_MATURITY` in qevranta-wallet/src/params.rs. If that
            // constant ever changes, update this string with it.
            _balanceRow('Maturing', _amount(b.maturing, hidden),
                'Mined coins under 100 confirmations.'),
            _balanceRow('Shieldable', _amount(b.shieldable, hidden),
                'Mature mined coins. Shield them to spend.'),
          ],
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
                // ZMR Mainnet is Orchard-only from height 1 (Sapling never
                // spendable) and the Testnet is Orchard-only from NU2; ZEC
                // still spends Sapling. So "this network" is the honest
                // wording -- there is no testnet-only case to claim.
                '${_amount(b.saplingFrozen, hidden)} $_ticker in Sapling notes can no longer be spent on this network.',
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

  /// Reads the mempool through the indexer. Only called after a sync: the read opens a
  /// stream for a few seconds, so it must not run on every screen build. Keeps what is on
  /// screen when the read fails or the wallet is busy.
  Future<void> _refreshPending() async {
    try {
      final pending = await WalletService.pendingIncoming();
      if (mounted) setState(() => _pending = pending);
    } catch (_) {}
  }

  /// Incoming payments that are still in the mempool. Kept apart from the balance on
  /// purpose: they are unconfirmed, can be replaced, and never reach the wallet's records.
  Widget _pendingCard() {
    final hidden = _balanceHidden;
    final total = _pending.fold<double>(
        0, (s, p) => s + (double.tryParse(p.amount) ?? 0));
    final shown = total.toStringAsFixed(8);
    return Container(
      padding: const EdgeInsets.all(16),
      decoration: BoxDecoration(
          color: kCard, borderRadius: BorderRadius.circular(12)),
      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        const Text('Incoming (unconfirmed)',
            style: TextStyle(color: Colors.white70, fontSize: 12)),
        const SizedBox(height: 6),
        Text('${hidden ? '••••••' : shown} $_ticker',
            style: const TextStyle(fontSize: 16, fontWeight: FontWeight.w600)),
        const SizedBox(height: 6),
        Text(
            'In the mempool, not mined yet. Not in the balance until it is in a block.',
            style: const TextStyle(color: Colors.white54, fontSize: 11)),
        const SizedBox(height: 8),
        ..._pending.take(5).map((p) => Text(
              hidden
                  ? '${p.pool}  ••••••'
                  : '${p.pool}  +${p.amount} $_ticker',
              style: const TextStyle(fontSize: 12),
            )),
      ]),
    );
  }

  @override
  Widget build(BuildContext context) {
    final t = _tor;
    // The banner shows for every state in which traffic is blocked:
    // connecting (still blocking), blocked, and error.
    final blocked = t != null &&
        (t.state == TorState.blocked ||
            t.state == TorState.error ||
            t.state == TorState.connecting);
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
            onPressed: () => _openExempt(ReceiveScreen(coin: _coin)),
          ),
          IconButton(
            icon: const Icon(Icons.send),
            tooltip: 'Send',
            onPressed: _openSend,
          ),
          IconButton(
            icon: const Icon(Icons.swap_horiz),
            tooltip: 'Swap',
            onPressed: _openSwap,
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
            // ZMR: shielding mined coinbase is part of the consensus flow.
            if (_isZmr) ...[
              const SizedBox(height: 12),
              FilledButton(onPressed: _shield, child: const Text('Shield coinbase')),
            ],
            // ZEC: shielding transparent coins is optional and offered only
            // when there is transparent balance to move.
            if (_offersOptionalShield &&
                bal != null &&
                _hasTransparentToShield(bal)) ...[
              const SizedBox(height: 12),
              FilledButton(
                  onPressed: _shield,
                  child: const Text('Shield transparent funds')),
            ],
            // ZEC: Ironwood pool (Nu6.3 onward) — move Orchard, Sapling and mature
            // transparent balance into the wallet's own Ironwood address.
            if (_caps.ironwood &&
                bal != null &&
                _hasBalanceToShieldToIronwood(bal)) ...[
              const SizedBox(height: 12),
              FilledButton(
                  onPressed: _shieldToIronwood,
                  child: const Text('Shield balance to Ironwood')),
            ],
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
          if (_pending.isNotEmpty) ...[
            _pendingCard(),
            const SizedBox(height: 16),
          ],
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
              final outgoing = h.net.startsWith('-');
              return ListTile(
                dense: true,
                contentPadding: EdgeInsets.zero,
                leading: Icon(
                  outgoing ? Icons.call_made : Icons.call_received,
                  color: outgoing ? Colors.orangeAccent : Colors.greenAccent,
                  size: 18,
                ),
                title: Text(
                  _balanceHidden
                      ? '•••••• $_ticker'
                      : '${h.net.startsWith('-') ? '' : '+'}${h.net} $_ticker',
                  style: const TextStyle(fontSize: 13),
                ),
                subtitle: Text(_fmtHist(h, _balanceHidden),
                    style: const TextStyle(fontSize: 11, color: Colors.white54)),
              );
            }),
          ],
          const SizedBox(height: 32),
          if (_coinLoaded) BrandNotice(coin: _coin),
        ]),
      ),
    );
  }
}
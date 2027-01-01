import 'dart:io';
import 'dart:math';

import 'package:material_ui/material_ui.dart';

import '../main.dart';
import '../services/clipboard_guard.dart';
import '../services/paths.dart';
import '../services/security.dart';
import '../services/wallet_service.dart';
import '../services/wallet_store.dart';
import 'home.dart';

/// Creates a named wallet, shows the 24-word seed once, verifies 3 words, and
/// only then makes the wallet visible.
///
/// Until verification the wallet is written as `<name>`.wallet.pending, which the
/// wallet list never shows. Verification closes it, renames it to `<name>`.wallet,
/// registers it, and reopens it. Backing out before verification deletes the
/// pending file. Backing out after verification keeps the wallet.
class CreateScreen extends StatefulWidget {
  const CreateScreen({super.key});

  @override
  State<CreateScreen> createState() => _CreateScreenState();
}

class _CreateScreenState extends State<CreateScreen> {
  final _name = TextEditingController();
  final _pass = TextEditingController();
  final List<TextEditingController> _quizAnswers = [
    TextEditingController(),
    TextEditingController(),
    TextEditingController(),
  ];

  String _walletName = '';
  String _seed = '';
  List<String> _words = [];
  List<int> _quizIdx = [];
  bool _busy = false;
  bool _showSeed = false;
  int _stage = 0;
  String _network = kDefaultNetwork;
  String _coin = kDefaultCoin;
  String _err = '';
  String? _pendingPath;
  bool _opened = false;
  bool _generating = false;

  /// The birthday the new wallet was stored with (node tip rounded back to
  /// the nearest 1000), shown on the seed page so the user sees the scan start.
  int? _birthday;

  @override
  void initState() {
    super.initState();
    // Seed words are shown and typed on this screen: keep them out of
    // screenshots and the recents preview.
    ScreenSecurity.enable();
  }

  /// Drops the seed words and the quiz answers from state and controllers.
  void _clearSeed() {
    _seed = '';
    _words = [];
    _quizIdx = [];
    for (final c in _quizAnswers) {
      c.clear();
    }
  }

  @override
  void dispose() {
    // Seed material leaves state as soon as the screen is gone, so verified
    // words do not linger in widget state (they live in the encrypted wallet
    // file and nowhere else in Dart memory beyond this screen's lifetime).
    _clearSeed();
    _pass.clear();
    ScreenSecurity.disable();
    _name.dispose();
    _pass.dispose();
    for (final c in _quizAnswers) {
      c.dispose();
    }
    super.dispose();
  }

  /// A second tap while the first is still in progress does nothing: the guard is
  /// set before the first await, unlike `_busy`, which is set after it.
  Future<void> _generate() async {
    if (_generating) return;
    _generating = true;
    try {
      await _generateOnce();
    } finally {
      _generating = false;
    }
  }

  Future<void> _generateOnce() async {
    final name = _name.text.trim();
    if (!AppPaths.isValidWalletName(name)) {
      setState(() => _err = AppPaths.nameRule);
      return;
    }
    if (_pass.text.length < kMinWalletPassphrase) {
      setState(() => _err =
          'Passphrase must be at least $kMinWalletPassphrase characters.');
      return;
    }
    final finalPath = AppPaths.walletPath(name);
    if (File(finalPath).existsSync() ||
        WalletStore.load().any((w) => w.path == finalPath)) {
      setState(() => _err =
          'A wallet named "$name" already exists. Choose another name.');
      return;
    }

    // The wallet's birthday (where its scan starts) is the node tip rounded
    // back to the nearest 1000. Probe the node first and let the user confirm
    // it. If the node cannot be reached a new wallet would otherwise be stored
    // with birthday 1 — a full scan from the first block — so the user is
    // warned and can cancel instead of being given a wallet that will scan for
    // hours. (A wallet cannot be pointed at a different node yet: the node
    // setting lives in Settings, after a wallet is open. Future gRPC work.)
    int? birthday;
    try {
      final tip = await WalletService.nodeTip(coin: _coin, network: _network);
      birthday = (tip ~/ 1000) * 1000;
    } catch (_) {
      birthday = null;
    }
    if (!mounted) return;

    if (birthday == null) {
      final label = _coin == 'zcash' ? 'ZEC' : 'ZMR';
      final proceed = await showDialog<bool>(
        context: context,
        builder: (ctx) => AlertDialog(
          title: const Text('Node not reachable'),
          content: Text(
              'Qevranta could not reach the $label $_network node to read the '
              'current block, so the new wallet would start scanning from the '
              'first block (birthday 1). That scan can take a long time.\n\n'
              'You can continue and scan from block 1, or cancel and try '
              'again once the node is reachable.'),
          actions: [
            TextButton(
                onPressed: () => Navigator.pop(ctx, false),
                child: const Text('Cancel')),
            TextButton(
                onPressed: () => Navigator.pop(ctx, true),
                child: const Text('Continue anyway')),
          ],
        ),
      );
      if (proceed != true) return;
    }

    final pending = AppPaths.pendingWalletPath(name);
    // A pending file with this name was never verified and never listed, so a
    // new attempt may replace it.
    AppPaths.deleteWalletFiles(pending);

    setState(() {
      _busy = true;
      _err = '';
    });
    try {
      final created = await WalletService.create(
        path: pending,
        passphrase: _pass.text,
        network: _network,
        coin: _coin,
      );
      _words = created.words.trim().split(RegExp(r'\s+'));
      // Quiz indices are not secret, but a CSPRNG costs nothing and keeps
      // the habit for anything that ever does matter.
      final rng = Random.secure();
      final s = <int>{};
      while (s.length < 3) {
        s.add(rng.nextInt(_words.length));
      }
      _quizIdx = s.toList()..sort();
      _walletName = name;
      _pendingPath = pending;
      _birthday = created.birthday;
      if (!mounted) return;
      setState(() {
        _seed = created.words;
        _stage = 1;
        _showSeed = false;
      });
    } catch (e) {
      AppPaths.deleteWalletFiles(pending);
      if (mounted) setState(() => _err = '$e');
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Future<void> _verify() async {
    for (var i = 0; i < 3; i++) {
      if (_quizAnswers[i].text.trim().toLowerCase() !=
          _words[_quizIdx[i]].toLowerCase()) {
        setState(() => _err = 'Word ${_quizIdx[i] + 1} does not match.');
        return;
      }
    }
    final pending = _pendingPath;
    if (pending == null) {
      setState(() => _err = 'No unverified wallet to finish. Start again.');
      return;
    }
    final finalPath = AppPaths.walletPath(_walletName);

    setState(() {
      _busy = true;
      _err = '';
    });
    try {
      // Release the file before renaming it. Windows will not move an open file.
      await WalletService.close();
      if (File(finalPath).existsSync()) {
        throw StateError('a wallet named "$_walletName" already exists');
      }
      final lock = File('$pending.lock');
      File(pending).renameSync(finalPath);
      if (lock.existsSync()) lock.deleteSync();
      _pendingPath = null;
      WalletStore.add(WalletEntry(
        name: _walletName,
        path: finalPath,
        network: _network,
        coin: _coin,
      ));
      try {
        await WalletService.open(path: finalPath, passphrase: _pass.text);
        _opened = true;
      } catch (e) {
        _err = 'The wallet is saved, but could not be opened now: $e. '
            'Open it from the wallet list.';
      }
      // The seed is verified and the wallet is saved: the words and the passphrase
      // are no longer needed in this screen.
      _clearSeed();
      _pass.clear();
      if (mounted) setState(() => _stage = 3);
    } catch (e) {
      if (mounted) setState(() => _err = 'Could not finish the wallet: $e');
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  /// Shown when the user backs out before verification. "Keep" returns to the
  /// seed screen; "Delete" removes the unverified wallet completely.
  Future<void> _confirmAbandon() async {
    if (_stage == 0 || _stage == 3) return;
    final keep = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: const Text('Abandon wallet creation?'),
        content: const Text(
            'You have not verified your seed words yet.\n\n'
            'Keep the wallet: go back and write down and verify the words.\n\n'
            'Delete the wallet: this unverified wallet has never received '
            'funds, so nothing is lost. But unless you wrote the seed down, '
            'it can never be recovered - the choice is now or never.'),
        actions: [
          TextButton(
              onPressed: () => Navigator.pop(ctx, false),
              child: const Text('Keep wallet')),
          FilledButton(
              onPressed: () => Navigator.pop(ctx, true),
              child: const Text('Delete wallet')),
        ],
      ),
    );
    if (!mounted) return;
    if (keep != true) {
      setState(() => _stage = 1);
      return;
    }
    await _abandon();
  }

  Future<void> _abandon() async {
    final pending = _pendingPath;
    _pendingPath = null;
    // Seed material and the passphrase leave state as soon as the user abandons,
    // not just at screen teardown.
    _clearSeed();
    _pass.clear();
    // Release the Rust wallet first: on Windows its file handles block deletion.
    try {
      await WalletService.close();
    } catch (_) {}
    if (pending != null) AppPaths.deleteWalletFiles(pending);
    if (mounted) Navigator.of(context).pop();
  }

  void _continue() {
    if (_opened) {
      Navigator.pushAndRemoveUntil(
        context,
        MaterialPageRoute(builder: (_) => const HomeScreen()),
        (r) => false,
      );
    } else {
      Navigator.of(context).popUntil((r) => r.isFirst);
    }
  }

  @override
  Widget build(BuildContext context) {
    return PopScope(
      // Before verification the back button asks first. After verification the
      // wallet is kept, so the screen can close without a prompt.
      canPop: _stage == 0 || _stage == 3,
      onPopInvokedWithResult: (bool didPop, Object? result) async {
        if (didPop) return;
        await _confirmAbandon();
      },
      child: Scaffold(
        appBar: AppBar(title: const Text('Create Wallet')),
        body: SingleChildScrollView(
          padding: const EdgeInsets.all(20),
          child: _busy
              ? const Center(child: CircularProgressIndicator())
              : _buildStage(),
        ),
      ),
    );
  }

  Widget _buildStage() {
    switch (_stage) {
      case 0:
        return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          TextField(
            controller: _name,
            decoration: const InputDecoration(
                labelText: 'Wallet name', border: OutlineInputBorder()),
          ),
          const SizedBox(height: 6),
          Text(AppPaths.nameRule,
              style: const TextStyle(color: Colors.white54, fontSize: 11)),
          const SizedBox(height: 12),
          TextField(
            controller: _pass,
            obscureText: true,
            decoration: InputDecoration(
                labelText: 'Passphrase (min $kMinWalletPassphrase chars)',
                border: const OutlineInputBorder()),
          ),
          const SizedBox(height: 12),
          const Align(
            alignment: Alignment.centerLeft,
            child: Text('Coin',
                style: TextStyle(color: Colors.white70, fontSize: 12)),
          ),
          const SizedBox(height: 6),
          SegmentedButton<String>(
            segments: const [
              ButtonSegment(value: 'zecnero', label: Text('ZMR')),
              ButtonSegment(value: 'zcash', label: Text('ZEC')),
            ],
            selected: {_coin},
            onSelectionChanged: (s) => setState(() => _coin = s.first),
          ),
          const SizedBox(height: 12),
          const Align(
            alignment: Alignment.centerLeft,
            child: Text('Network',
                style: TextStyle(color: Colors.white70, fontSize: 12)),
          ),
          const SizedBox(height: 6),
          SegmentedButton<String>(
            segments: const [
              ButtonSegment(value: 'mainnet', label: Text('Mainnet')),
              ButtonSegment(value: 'testnet', label: Text('Testnet')),
            ],
            selected: {_network},
            onSelectionChanged: (s) => setState(() => _network = s.first),
          ),
          const SizedBox(height: 20),
          FilledButton(
              onPressed: _generate, child: const Text('Generate Wallet')),
          if (_err.isNotEmpty) ...[
            const SizedBox(height: 12),
            Text(_err, style: const TextStyle(color: Colors.redAccent)),
          ],
        ]);
      case 1:
        return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          Container(
            padding: const EdgeInsets.all(16),
            decoration: BoxDecoration(
                color: kCard, borderRadius: BorderRadius.circular(12)),
            child: Column(children: [
              const Text('WRITE DOWN YOUR 24 WORDS',
                  style: TextStyle(fontWeight: FontWeight.bold)),
              const SizedBox(height: 8),
              const Text(
                'These words are your only access to this wallet. Anyone who '
                'sees them can spend your funds. Shown once.',
                textAlign: TextAlign.center,
                style: TextStyle(fontSize: 12, color: Colors.white70),
              ),
              const SizedBox(height: 16),
              if (_birthday != null)
                Text(
                  'Scanning starts at block $_birthday (your birthday height: '
                  'the current block rounded back to the nearest 1000).',
                  textAlign: TextAlign.center,
                  style: const TextStyle(fontSize: 11, color: Colors.white54),
                ),
              const SizedBox(height: 16),
              if (!_showSeed)
                OutlinedButton(
                  onPressed: () => setState(() => _showSeed = true),
                  child: const Text('Reveal words'),
                )
              else ...[
                Text(_seed,
                    textAlign: TextAlign.center,
                    style: const TextStyle(
                        fontSize: 16, height: 1.6, fontFamily: 'monospace')),
                const SizedBox(height: 12),
                // Copy goes through ClipboardGuard: it clears after 45s and when the
                // app locks or goes to the background.
                OutlinedButton.icon(
                  icon: const Icon(Icons.copy, size: 16),
                  label: const Text('Copy words'),
                  onPressed: () async {
                    final messenger = ScaffoldMessenger.of(context);
                    await ClipboardGuard.copy(_seed);
                    if (!mounted) return;
                    messenger.showSnackBar(const SnackBar(
                        content:
                            Text('Copied - clears from the clipboard in 45s.'),
                        duration: Duration(seconds: 2)));
                  },
                ),
              ],
            ]),
          ),
          const SizedBox(height: 20),
          FilledButton(
            onPressed: () => setState(() => _stage = 2),
            child: const Text('I wrote them down'),
          ),
        ]);
      case 2:
        return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          const Text('Verify your seed'),
          const SizedBox(height: 8),
          for (var i = 0; i < 3; i++) ...[
            TextField(
              controller: _quizAnswers[i],
              decoration: InputDecoration(
                labelText: 'Word ${_quizIdx[i] + 1}',
                border: const OutlineInputBorder(),
              ),
            ),
            const SizedBox(height: 12),
          ],
          if (_err.isNotEmpty) ...[
            Text(_err, style: const TextStyle(color: Colors.redAccent)),
            const SizedBox(height: 12),
          ],
          FilledButton(onPressed: _verify, child: const Text('Verify')),
        ]);
      default:
        return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          const Icon(Icons.check_circle, color: Colors.greenAccent, size: 64),
          const SizedBox(height: 16),
          const Text('Wallet created!',
              textAlign: TextAlign.center,
              style: TextStyle(fontSize: 20, fontWeight: FontWeight.bold)),
          if (_err.isNotEmpty) ...[
            const SizedBox(height: 12),
            Text(_err,
                textAlign: TextAlign.center,
                style: const TextStyle(color: Colors.redAccent)),
          ],
          const SizedBox(height: 20),
          FilledButton(
            onPressed: _continue,
            child: Text(_opened ? 'Continue' : 'Back to wallet list'),
          ),
        ]);
    }
  }
}
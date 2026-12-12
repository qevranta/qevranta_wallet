import 'dart:io';
import 'dart:math';

import 'package:material_ui/material_ui.dart';

import '../main.dart';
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
  String _err = '';
  String? _pendingPath;
  bool _opened = false;

  @override
  void initState() {
    super.initState();
    // Seed words are shown and typed on this screen: keep them out of
    // screenshots and the recents preview.
    ScreenSecurity.enable();
  }

  @override
  void dispose() {
    ScreenSecurity.disable();
    _name.dispose();
    _pass.dispose();
    for (final c in _quizAnswers) {
      c.dispose();
    }
    super.dispose();
  }

  Future<void> _generate() async {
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

    final pending = AppPaths.pendingWalletPath(name);
    // A pending file with this name was never verified and never listed, so a
    // new attempt may replace it.
    AppPaths.deleteWalletFiles(pending);

    setState(() {
      _busy = true;
      _err = '';
    });
    try {
      final seed = await WalletService.create(
        path: pending,
        passphrase: _pass.text,
        network: _network,
      );
      _words = seed.trim().split(' ');
      final rng = Random();
      final s = <int>{};
      while (s.length < 3) {
        s.add(rng.nextInt(_words.length));
      }
      _quizIdx = s.toList()..sort();
      _walletName = name;
      _pendingPath = pending;
      if (!mounted) return;
      setState(() {
        _seed = seed;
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
      ));
      try {
        await WalletService.open(path: finalPath, passphrase: _pass.text);
        _opened = true;
      } catch (e) {
        _err = 'The wallet is saved, but could not be opened now: $e. '
            'Open it from the wallet list.';
      }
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
            'Delete the wallet: the file is permanently removed. Only do this '
            'if you are sure you have NOT already written the seed down.'),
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
              if (!_showSeed)
                OutlinedButton(
                  onPressed: () => setState(() => _showSeed = true),
                  child: const Text('Reveal words'),
                )
              else
                Text(_seed,
                    textAlign: TextAlign.center,
                    style: const TextStyle(
                        fontSize: 16, height: 1.6, fontFamily: 'monospace')),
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
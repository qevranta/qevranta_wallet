import 'dart:io';

import 'package:material_ui/material_ui.dart';
import 'package:path/path.dart' as p;

import '../main.dart';
import '../services/backup_file.dart';
import '../services/coin_caps.dart';
import '../services/paths.dart';
import '../services/security.dart';
import '../services/wallet_service.dart';
import '../services/wallet_store.dart';
import '../src/rust/api/simple.dart' show BackupInfo;
import '../widgets/brand.dart';
import 'create.dart';
import 'home.dart';

class PickerScreen extends StatefulWidget {
  const PickerScreen({super.key});

  @override
  State<PickerScreen> createState() => _PickerScreenState();
}

class _PickerScreenState extends State<PickerScreen> {
  List<WalletEntry> _wallets = [];

  @override
  void initState() {
    super.initState();
    _refresh();
  }

  /// Loads the wallet index and merges in any .wallet files on disk that the
  /// index does not know about. Unverified .wallet.pending files are never
  /// listed.
  void _refresh() {
    _discoverOrphans();
    final list = WalletStore.load();
    // Group by coin (ZMR first, then ZEC), then by wallet name, so the list is
    // stable and a ZEC wallet is not buried among ZMR ones. Unknown coins sort
    // after both (rank 2) rather than being hidden.
    int coinRank(String coin) => switch (coin) {
          'zecnero' => 0,
          'zcash' => 1,
          _ => 2,
        };
    list.sort((a, b) {
      final byCoin = coinRank(a.coin).compareTo(coinRank(b.coin));
      if (byCoin != 0) return byCoin;
      return a.name.toLowerCase().compareTo(b.name.toLowerCase());
    });
    setState(() => _wallets = list);
  }

  void _discoverOrphans() {
    final dir = AppPaths.walletDir;
    final known = WalletStore.load().map((w) => w.path).toSet();
    try {
      for (final f in Directory(dir).listSync()) {
        if (f is File &&
            f.path.endsWith('.wallet') &&
            !known.contains(f.path)) {
          WalletStore.add(WalletEntry(
            name: p.basenameWithoutExtension(f.path),
            path: f.path,
            network: kDefaultNetwork,
          ));
        }
      }
    } catch (_) {
      // Directory missing or unreadable: nothing to discover.
    }
  }

  void _snack(String msg) {
    if (!mounted) return;
    ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text(msg)));
  }

  Future<void> _unlock(WalletEntry w) async {
    final pass = await _promptPassphrase(context, title: 'Passphrase');
    if (!mounted || pass == null) return;
    try {
      await WalletService.open(path: w.path, passphrase: pass);
      // The wallet itself is the source of truth for its network -- a local
      // read with no node contact. Orphan discovery may have registered this
      // file with the default label; if the wallet says otherwise, repair the
      // entry so the node directory filters correctly from now on.
      try {
        final actual = await WalletService.network();
        var actualCoin = w.coin;
        try {
          actualCoin = await WalletService.coin();
        } catch (_) {}
        if (actual != w.network || actualCoin != w.coin) {
          WalletStore.add(WalletEntry(
              name: w.name, path: w.path, network: actual, coin: actualCoin));
        }
      } catch (_) {
        // Wallet busy or the read failed: the label stays as-is. Harmless -
        // the next successful unlock retries the repair.
      }
      if (!mounted) return;
      Navigator.push(
          context, MaterialPageRoute(builder: (_) => const HomeScreen()));
    } catch (e) {
      if (mounted) _snack('Unlock failed: $e');
    }
  }

  /// Restore from a 24-word seed typed in by hand.
  Future<void> _restoreFromSeed() async {
    ScreenSecurity.enable();
    try {
      final name = await _promptText(context, 'Wallet name');
      if (!mounted || name == null || name.isEmpty) return;
      if (!AppPaths.isValidWalletName(name)) {
        _snack(AppPaths.nameRule);
        return;
      }
      final seed = await _promptText(context, '24-word seed', multiline: true);
      if (!mounted || seed == null || seed.isEmpty) return;
      final birthdayStr =
          await _promptText(context, 'Birthday height (optional)');
      if (!mounted) return;
      int? birthday;
      if (birthdayStr != null && birthdayStr.isNotEmpty) {
        final parsed = int.tryParse(birthdayStr);
        if (parsed == null || parsed < 1) {
          _snack('Birthday height must be a positive block number.');
          return;
        }
        birthday = parsed;
      }
      final network = await _promptNetwork(context);
      if (!mounted || network == null) return;
      final coin = await _promptCoin(context);
      if (!mounted || coin == null) return;
      await _performRestore(
        name: name,
        words: seed,
        network: network,
        birthday: birthday,
        coin: coin,
      );
    } finally {
      ScreenSecurity.disable();
    }
  }

  /// Restore from an encrypted backup file. The words, network, and birthday come
  /// from the file, so the user only supplies a name and a new passphrase.
  Future<void> _restoreFromBackup() async {
    ScreenSecurity.enable();
    try {
      final json = await _pickBackup();
      if (!mounted || json == null) return;
      final bpass =
          await _promptPassphrase(context, title: 'Backup passphrase');
      if (!mounted || bpass == null || bpass.isEmpty) return;
      final info = await _parseBackup(json, bpass);
      if (!mounted || info == null) return;
      final name = await _promptText(context, 'Name for this wallet');
      if (!mounted || name == null || name.isEmpty) return;
      if (!AppPaths.isValidWalletName(name)) {
        _snack(AppPaths.nameRule);
        return;
      }
      await _performRestore(
        name: name,
        words: info.words,
        network: info.network,
        birthday: info.birthday,
        coin: info.coin,
      );
    } finally {
      ScreenSecurity.disable();
    }
  }

  Future<String?> _pickBackup() async {
    try {
      return await SystemUi.run(() => BackupFile.pick());
    } catch (e) {
      _snack('Could not open the file: $e');
      return null;
    }
  }

  Future<BackupInfo?> _parseBackup(String json, String bpass) async {
    try {
      return await BackupFile.parse(backupJson: json, backupPassphrase: bpass);
    } catch (e) {
      _snack('$e');
      return null;
    }
  }

  /// Shared restore path for the seed and backup-file flows.
  Future<void> _performRestore({
    required String name,
    required String words,
    required String network,
    int? birthday,
    String coin = kDefaultCoin,
  }) async {
    if (!AppPaths.isValidWalletName(name)) {
      _snack(AppPaths.nameRule);
      return;
    }
    final path = AppPaths.walletPath(name);
    if (File(path).existsSync() || WalletStore.load().any((w) => w.path == path)) {
      _snack('A wallet named "$name" already exists. Choose another name.');
      return;
    }
    final pass =
        await _promptPassphrase(context, title: 'New wallet passphrase');
    if (!mounted || pass == null) return;
    if (pass.length < kMinWalletPassphrase) {
      _snack('Passphrase must be at least $kMinWalletPassphrase characters.');
      return;
    }
    // Register BEFORE the slow scan: an interrupted restore must still leave a
    // wallet the list can open.
    WalletStore.add(
        WalletEntry(name: name, path: path, network: network, coin: coin));
    _refresh();
    try {
      await WalletService.restore(
        path: path,
        passphrase: pass,
        words: words,
        network: network,
        birthday: birthday,
        coin: coin,
      );
      if (!mounted) return;
      Navigator.push(
          context, MaterialPageRoute(builder: (_) => const HomeScreen()));
    } catch (e) {
      // A restore that failed leaves nothing behind. The seed still recovers the
      // wallet, so removing the partial file loses nothing.
      AppPaths.deleteWalletFiles(path);
      WalletStore.remove(path);
      if (mounted) {
        _refresh();
        _snack('Restore failed: $e');
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(title: const Text('Qevranta Wallets')),
      body: ListView(padding: const EdgeInsets.all(20), children: [
        if (_wallets.isEmpty)
          const Padding(
            padding: EdgeInsets.all(16),
            child: Text('No wallets yet. Add one below.',
                textAlign: TextAlign.center),
          ),
        ..._wallets.map((w) {
          return Card(
            color: kCard,
            child: ListTile(
              leading: CoinMark(coin: w.coin, size: 32),
              title: Text(w.name),
              subtitle: Text('${CoinCaps.of(w.coin).ticker} · ${w.network}'),
              trailing: const Icon(Icons.chevron_right),
              onTap: () => _unlock(w),
            ),
          );
        }),
        const SizedBox(height: 20),
        FilledButton.icon(
          // Awaited, so the list refreshes with any wallet the Create flow
          // registered (restore flows already refresh; this closes the gap
          // where a created wallet was invisible until the next rebuild).
          onPressed: () async {
            await Navigator.push(context,
                MaterialPageRoute(builder: (_) => const CreateScreen()));
            _refresh();
          },
          icon: const Icon(Icons.add),
          label: const Text('Create new wallet'),
        ),
        const SizedBox(height: 10),
        OutlinedButton.icon(
          onPressed: _restoreFromBackup,
          icon: const Icon(Icons.file_open),
          label: const Text('Restore from backup file'),
        ),
        const SizedBox(height: 10),
        OutlinedButton.icon(
          onPressed: _restoreFromSeed,
          icon: const Icon(Icons.restore),
          label: const Text('Restore from seed words'),
        ),
      ]),
    );
  }
}

Future<String?> _promptText(BuildContext context, String label,
    {bool multiline = false}) async {
  final c = TextEditingController();
  final r = await showDialog<String>(
    context: context,
    builder: (ctx) => AlertDialog(
      title: Text(label),
      content: TextField(
        controller: c,
        minLines: multiline ? 3 : 1,
        maxLines: multiline ? 5 : 1,
        // Multiline is the SEED-RESTORE field: secret material typed in plain
        // view. Keep keyboards from learning or suggesting with it. (Ob-scured
        // passphrase fields get this by default; this field is not obscured.)
        enableSuggestions: false,
        autocorrect: false,
        decoration: const InputDecoration(border: OutlineInputBorder()),
      ),
      actions: [
        TextButton(
            onPressed: () => Navigator.pop(ctx), child: const Text('Cancel')),
        TextButton(
            onPressed: () => Navigator.pop(ctx, c.text.trim()),
            child: const Text('OK')),
      ],
    ),
  );
  // Delay disposal until the dialog has finished its exit animation.
  WidgetsBinding.instance.addPostFrameCallback((_) => c.dispose());
  return r;
}

Future<String?> _promptCoin(BuildContext context) async {
  var selected = kDefaultCoin;
  return showDialog<String>(
    context: context,
    builder: (ctx) => StatefulBuilder(
      builder: (ctx, setSt) => AlertDialog(
        title: const Text('Coin'),
        content: SegmentedButton<String>(
          segments: const [
            ButtonSegment(value: 'zecnero', label: Text('ZMR')),
            ButtonSegment(value: 'zcash', label: Text('ZEC')),
          ],
          selected: {selected},
          onSelectionChanged: (s) => setSt(() => selected = s.first),
        ),
        actions: [
          TextButton(
              onPressed: () => Navigator.pop(ctx),
              child: const Text('Cancel')),
          TextButton(
              onPressed: () => Navigator.pop(ctx, selected),
              child: const Text('OK')),
        ],
      ),
    ),
  );
}

Future<String?> _promptNetwork(BuildContext context) async {
  var selected = kDefaultNetwork;
  return showDialog<String>(
    context: context,
    builder: (ctx) => StatefulBuilder(
      builder: (ctx, setSt) => AlertDialog(
        title: const Text('Network'),
        content: SegmentedButton<String>(
          segments: const [
            ButtonSegment(value: 'mainnet', label: Text('Mainnet')),
            ButtonSegment(value: 'testnet', label: Text('Testnet')),
          ],
          selected: {selected},
          onSelectionChanged: (s) => setSt(() => selected = s.first),
        ),
        actions: [
          TextButton(
              onPressed: () => Navigator.pop(ctx),
              child: const Text('Cancel')),
          TextButton(
              onPressed: () => Navigator.pop(ctx, selected),
              child: const Text('OK')),
        ],
      ),
    ),
  );
}

Future<String?> _promptPassphrase(BuildContext context,
    {String title = 'Passphrase'}) async {
  final c = TextEditingController();
  final r = await showDialog<String>(
    context: context,
    builder: (ctx) => AlertDialog(
      title: Text(title),
      content: TextField(
        controller: c,
        obscureText: true,
        decoration: const InputDecoration(border: OutlineInputBorder()),
      ),
      actions: [
        TextButton(
            onPressed: () => Navigator.pop(ctx), child: const Text('Cancel')),
        TextButton(
            onPressed: () => Navigator.pop(ctx, c.text),
            child: const Text('OK')),
      ],
    ),
  );
  WidgetsBinding.instance.addPostFrameCallback((_) => c.dispose());
  return r;
}
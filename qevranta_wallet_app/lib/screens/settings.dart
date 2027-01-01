import 'dart:async';
import 'package:material_ui/material_ui.dart';
import '../main.dart';
import '../services/clipboard_guard.dart';
import '../services/coin_caps.dart';
import '../services/device_lock.dart';
import '../services/node_directory.dart';
import '../services/reauth.dart';
import '../services/security.dart';
import '../services/wallet_service.dart';
import '../services/wallet_store.dart';
import '../widgets/reveal.dart';
import '../widgets/tor_status.dart' show torPillLabel;
import 'backup.dart';

/// Settings apply and save as you change them. Only the node URL keeps an
/// explicit Apply button, because a half-typed URL must never take effect.
class SettingsScreen extends StatefulWidget {
  const SettingsScreen({super.key});

  @override
  State<SettingsScreen> createState() => _SettingsScreenState();
}

class _SettingsScreenState extends State<SettingsScreen> {
  final _urlCtrl = TextEditingController();
  final _rescanCtrl = TextEditingController();

  // The saved Tor setting. It flips at once while a change runs, then is
  // re-read from disk, so the switch always shows what was actually saved.
  bool _torOn = true;
  bool _torBusy = false;
  TorSummary? _torSummary;
  bool _nodeBusy = false;
  // Sync source: the hosted indexer, shown only where one exists for the open wallet.
  bool _indexerHosted = false;
  bool _indexerOn = false;
  bool _indexerBusy = false;
  // The user's own indexer address, '' for the hosted one.
  String _indexerUrl = '';
  String? _flash;
  Timer? _flashTimer;
  Timer? _poll;

  /// The network whose node directory is shown. Tracks the open wallet so the
  /// directory never offers a node the wallet cannot use.
  String _network = kDefaultNetwork;

  /// The coin whose node directory is shown. Tracks the open wallet the same
  /// way as [_network].
  String _coin = kDefaultCoin;

  bool _autoShield = true;
  bool _deviceLockOn = false;
  bool _sendRequirePassphrase = true;

  String _exportAddress = '';
  String _exportViewKey = '';
  String _exportSeed = '';

  String _miningAddress = '';
  bool _miningBusy = false;

  /// Loads the transparent payout address. On demand only (button tap): the
  /// address is stable, so there is nothing to refresh automatically.
  Future<void> _loadMiningAddress() async {
    setState(() => _miningBusy = true);
    try {
      final a = await WalletService.miningAddress();
      if (mounted) setState(() => _miningAddress = a);
    } catch (e) {
      if (mounted) _snack('Could not load the payout address: $e');
    } finally {
      if (mounted) setState(() => _miningBusy = false);
    }
  }

  @override
  void initState() {
    super.initState();
    // The export section reveals the viewing key: keep the whole screen out
    // of screenshots and the recents preview while it is open.
    ScreenSecurity.enable();
    final cfg = NodeStore.load();
    _torOn = cfg.useTor;
    _urlCtrl.text = cfg.url ?? '';
    _autoShield = AutoShieldStore.load().enabled;
    _deviceLockOn = DeviceLock.instance.enabled;
    _sendRequirePassphrase = SendAuthStore.load().requirePassphrase;
    _refreshTor();
    _poll = Timer.periodic(const Duration(seconds: 2), (_) => _refreshTor());
    _loadOpenNetwork();
    DeviceLock.instance.addListener(_onLockChanged);
  }

  /// An app lock drops the revealed seed and viewing key from state: the screen may be
  /// left on, but no secret should stay in Dart memory while the app is locked.
  void _onLockChanged() {
    if (!DeviceLock.instance.locked) return;
    if (!mounted) return;
    setState(() {
      _exportSeed = '';
      _exportViewKey = '';
      _exportAddress = '';
    });
  }

  /// Which network the open wallet is on, so the node directory filters
  /// correctly. No wallet open: the default network.
  Future<void> _loadOpenNetwork() async {
    try {
      final n = await WalletService.network();
      if (mounted) setState(() => _network = n);
    } catch (_) {
      // No wallet open, or the wallet is busy. Keep the default.
    }
    try {
      final c = await WalletService.coin();
      if (mounted) setState(() => _coin = c);
    } catch (_) {
      // No wallet open, or the wallet is busy. Keep the default.
    }
  }

  /// Selects a directory node (preset or custom). Onion nodes need Tor, so a
  /// Tor-off selection is refused before anything is applied or saved.
  Future<void> _selectNode(NodeEntry entry, {bool authorised = false}) async {
    final cfg = NodeStore.load();
    // The same refusal covers "default": resolve the effective URL (explicit
    // selection, or the network's default node) before the onion check.
    if (!cfg.useTor && isOnionHost(entry.url)) {
      _snack('Onion addresses only work through Tor. Turn Tor on first.');
      return;
    }
    if (!cfg.useTor && !isOnionHost(entry.url)) {
      _snack('Tor is off: this clearnet node sees your IP address and wallet queries.');
    }
    if (!authorised && !await _confirmNode(entry.url)) return;
    setState(() => _nodeBusy = true);
    final err = await WalletService.applyNodeUrl(entry.url);
    if (!mounted) return;
    setState(() {
      _nodeBusy = false;
      _urlCtrl.text = entry.url;
    });
    if (err != null) {
      _snack(err);
    } else {
      _flashSaved('Node: ${entry.name}. Saved.');
    }
    await _refreshTor();
  }

  /// Back to the default node for the network (empty URL).
  Future<void> _clearNode() async {
    final cfg = NodeStore.load();
    final effective = cfg.url ?? defaultNodeUrl(_network, coin: _coin);
    if (!cfg.useTor && isOnionHost(effective)) {
      _snack('The default node for $_network is a .onion address, which '
          'only works through Tor. Turn Tor on first.');
      return;
    }
    // The URL shown in the dialog: the default node's when no explicit one is set.
    if (!await _confirmNode(effective ?? 'the default node for $_network')) return;
    setState(() => _nodeBusy = true);
    final err = await WalletService.applyNodeUrl('');
    if (!mounted) return;
    setState(() {
      _nodeBusy = false;
      _urlCtrl.text = '';
    });
    if (err != null) {
      _snack(err);
    } else {
      _flashSaved('Using the default node for $_network. Saved.');
    }
    await _refreshTor();
  }

  /// Adds a custom node to the directory, then selects it.
  Future<void> _addCustomNode() async {
    final nameCtl = TextEditingController();
    final urlCtl = TextEditingController();
    final result = await showDialog<(String, String)>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: const Text('Add a custom node'),
        content: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            TextField(
              controller: nameCtl,
              decoration: const InputDecoration(
                labelText: 'Name',
                hintText: 'e.g. My VPS node',
                border: OutlineInputBorder(),
              ),
            ),
            const SizedBox(height: 12),
            TextField(
              controller: urlCtl,
              decoration: const InputDecoration(
                labelText: 'URL',
                hintText: 'http://<your-node>.onion:9090',
                border: OutlineInputBorder(),
              ),
            ),
          ],
        ),
        actions: [
          TextButton(
              onPressed: () => Navigator.pop(ctx), child: const Text('Cancel')),
          FilledButton(
              onPressed: () => Navigator.pop(
                  ctx, (nameCtl.text.trim(), urlCtl.text.trim())),
              child: const Text('Add')),
        ],
      ),
    );
    final name = result?.$1 ?? '';
    final url = result?.$2 ?? '';
    if (name.isEmpty || url.isEmpty) return;
    final invalid = validateNodeUrl(url);
    if (invalid != null) {
      _snack(invalid);
      return;
    }
    // Authorised before the entry is stored, so a refused check leaves nothing behind.
    if (!await _confirmNode(url)) return;
    CustomNodeStore.add(NodeEntry(
        name: name, url: url, network: _network, coin: _coin, isPreset: false));
    // Select it right away: the user just chose it, so an extra tap adds
    // nothing. Failure to apply leaves the store entry but no selection.
    await _selectNode(
        NodeEntry(name: name, url: url, network: _network, coin: _coin, isPreset: false),
        authorised: true);
    if (mounted) setState(() {}); // refresh the directory list
  }

  /// Passphrase check for a node change; tells the user when it is refused.
  Future<bool> _confirmNode(String url) async {
    final ok = await SendAuth.confirmNodeChange(context, nodeUrl: url);
    if (!ok) _snack('Node not changed. Passphrase not confirmed.');
    return ok;
  }

  Future<void> _removeCustomNode(NodeEntry entry) async {
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text('Remove "${entry.name}"?'),
        content: const Text('You can add it again at any time.'),
        actions: [
          TextButton(
              onPressed: () => Navigator.pop(ctx, false),
              child: const Text('Cancel')),
          FilledButton(
              onPressed: () => Navigator.pop(ctx, true),
              child: const Text('Remove')),
        ],
      ),
    );
    if (confirmed != true) return;
    CustomNodeStore.remove(entry);
    if (mounted) setState(() {});
    _flashSaved('Removed ${entry.name}.');
  }

  @override
  void dispose() {
    _poll?.cancel();
    _flashTimer?.cancel();
    DeviceLock.instance.removeListener(_onLockChanged);
    ScreenSecurity.disable();
    // Exported secrets leave state with the screen (item 73).
    _exportAddress = '';
    _exportViewKey = '';
    _exportSeed = '';
    _urlCtrl.dispose();
    _rescanCtrl.dispose();
    super.dispose();
  }

  Future<void> _refreshTor() async {
    final s = await WalletService.torSummary();
    final hosted = await WalletService.syncIndexerHosted();
    final on = hosted && await WalletService.syncIndexerOn();
    final url = await WalletService.syncIndexerUrl();
    if (mounted) {
      setState(() {
        _torSummary = s;
        _indexerHosted = hosted;
        _indexerUrl = url;
        if (!_indexerBusy) _indexerOn = on;
      });
    }
  }

  Future<void> _setIndexer(bool on) async {
    setState(() {
      _indexerBusy = true;
      _indexerOn = on;
    });
    final err = await WalletService.setSyncIndexer(on);
    if (!mounted) return;
    setState(() {
      _indexerBusy = false;
      _indexerOn = err == null ? on : !on;
    });
    await _refreshTor();
    if (err != null) {
      _snack(err);
    } else {
      _flashSaved(on ? 'Syncing from the indexer. Saved.' : 'Syncing from your node. Saved.');
    }
  }

  /// Sets the user's own indexer address; empty returns to the hosted indexer. Checked
  /// before saving, so a refused address leaves the setting as it was.
  Future<void> _editIndexerUrl() async {
    final urlCtl = TextEditingController(text: _indexerUrl);
    final url = await showDialog<String>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: const Text('Indexer address'),
        content: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            const Text(
                'Leave empty to use the Qevranta indexer. Your own indexer must be a .onion address with a port.',
                style: TextStyle(fontSize: 12)),
            const SizedBox(height: 12),
            TextField(
              controller: urlCtl,
              decoration: const InputDecoration(
                labelText: 'URL',
                hintText: 'http://<your-indexer>.onion:9077',
                border: OutlineInputBorder(),
              ),
            ),
          ],
        ),
        actions: [
          TextButton(
              onPressed: () => Navigator.pop(ctx), child: const Text('Cancel')),
          FilledButton(
              onPressed: () => Navigator.pop(ctx, urlCtl.text.trim()),
              child: const Text('Save')),
        ],
      ),
    );
    urlCtl.dispose();
    if (url == null) return;
    final err = await WalletService.setSyncIndexerUrl(url);
    if (!mounted) return;
    if (err != null) {
      _snack(err);
      return;
    }
    if (mounted) setState(() => _indexerUrl = url);
    _flashSaved(url.isEmpty
        ? 'Indexer address reset to the Qevranta indexer.'
        : 'Indexer address saved. It applies at the next sync.');
  }

  void _flashSaved(String text) {
    _flashTimer?.cancel();
    setState(() => _flash = text);
    _flashTimer = Timer(const Duration(seconds: 2), () {
      if (mounted) setState(() => _flash = null);
    });
  }

  void _snack(String text) {
    if (!mounted) return;
    ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text(text)));
  }

  Future<void> _setTor(bool on) async {
    if (!on) {
      final ok = await showDialog<bool>(
        context: context,
        builder: (ctx) => AlertDialog(
          title: const Text('Turn off Tor?'),
          content: const Text(
              'Traffic will go straight to the node, so the node operator and '
              'your network can see your IP address and wallet queries. This '
              'takes effect and saves immediately.'),
          actions: [
            TextButton(
                onPressed: () => Navigator.pop(ctx, false),
                child: const Text('Keep Tor on')),
            FilledButton(
                onPressed: () => Navigator.pop(ctx, true),
                child: const Text('Turn off Tor')),
          ],
        ),
      );
      if (ok != true) return;
    }

    setState(() {
      _torBusy = true;
      _torOn = on;
    });
    final err = await WalletService.setTorRouting(on);
    if (!mounted) return;
    setState(() {
      _torBusy = false;
      _torOn = NodeStore.load().useTor;
    });
    await _refreshTor();
    if (err != null) {
      _snack(err);
    } else {
      _flashSaved(on ? 'Tor is on. Saved.' : 'Tor is off. Saved.');
    }
  }

  Future<void> _applyNode() async {
    final text = _urlCtrl.text.trim();
    // The same strict validator as every other entry path: parses the URL
    // (empty host, user info, whitespace all rejected), not just the scheme.
    final invalid = validateNodeUrl(text);
    if (invalid != null) {
      _snack(invalid);
      return;
    }
    if (!NodeStore.load().useTor && !isOnionHost(text)) {
      _snack('Tor is off: this clearnet node sees your IP address and wallet queries.');
    }
    if (!await _confirmNode(text)) return;
    setState(() => _nodeBusy = true);
    final err = await WalletService.applyNodeUrl(text);
    if (!mounted) return;
    setState(() => _nodeBusy = false);
    if (err != null) {
      _snack(err);
    } else {
      _flashSaved('Node saved.');
    }
    await _refreshTor();
  }

  Future<void> _setAutoShield(bool v) async {
    setState(() => _autoShield = v);
    try {
      // Awaited inside the try, so a failed write cannot slip past this
      // block and leave the switch lying about what was saved.
      await Future(() => AutoShieldStore.save(AutoShieldConfig(enabled: v)));
      _flashSaved(v ? 'Auto-shield is on. Saved.' : 'Auto-shield is off. Saved.');
    } catch (e) {
      // Revert the switch to what the store actually holds.
      if (mounted) setState(() => _autoShield = AutoShieldStore.load().enabled);
      _snack('Could not save auto-shield: $e');
    }
  }

  Future<void> _setDeviceLock(bool on) async {
    final err = await DeviceLock.instance.setEnabled(on);
    if (!mounted) return;
    setState(() => _deviceLockOn = DeviceLock.instance.enabled);
    if (err != null) _snack(err);
  }

  /// Turn the "require wallet passphrase to send" policy on or off. On = wallet
  /// passphrase authorises a send (default). Off = on Android with a device
  /// credential, the system prompt authorises a send instead.
  Future<void> _setSendRequirePassphrase(bool on) async {
    try {
      SendAuthStore.save(SendAuthConfig(requirePassphrase: on));
      if (mounted) setState(() => _sendRequirePassphrase = on);
    } catch (e) {
      if (mounted) {
        setState(() =>
            _sendRequirePassphrase = SendAuthStore.load().requirePassphrase);
      }
      _snack('Could not save the send setting: $e');
    }
  }

  void _openBackup() {
    Navigator.push(
        context, MaterialPageRoute(builder: (_) => const BackupScreen()));
  }

  Future<void> _rescan() async {
    final text = _rescanCtrl.text.trim();
    final height = text.isEmpty ? null : int.tryParse(text);
    // One validator, the same rule as the restore flow in the picker:
    // an explicit start block must be a real, positive block number.
    if (text.isNotEmpty && (height == null || height < 1)) {
      _snack('Enter a block number of 1 or higher.');
      return;
    }
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: const Text('Rescan wallet?'),
        content: Text(height == null
            ? 'Rescan from the current birthday. This may take a while.'
            : 'Rescan from block $height.\n\nNotes received before that block will be ignored.'),
        actions: [
          TextButton(
              onPressed: () => Navigator.pop(ctx, false),
              child: const Text('Cancel')),
          FilledButton(
              onPressed: () => Navigator.pop(ctx, true),
              child: const Text('Rescan')),
        ],
      ),
    );
    if (confirmed != true) return;
    try {
      final msg = await WalletService.rescan(birthday: height);
      _snack('$msg - press Sync to begin scanning.');
    } catch (e) {
      _snack('Rescan failed: $e');
    }
  }

  Future<void> _revealSeed() async {
    final entered = await showDialog<String>(
      context: context,
      builder: (ctx) => const _PassphrasePrompt(
        title: 'Reveal seed phrase',
        body: 'This reveals the seed phrase that controls every coin in this '
            'wallet. Anyone who sees it can spend your funds. Make sure '
            'nobody is watching your screen, then keep it offline and private.',
        action: 'Reveal seed',
      ),
    );
    if (entered == null || entered.isEmpty) return;
    try {
      final words = await WalletService.revealSeed(passphrase: entered);
      if (!mounted) return;
      setState(() => _exportSeed = words);
    } catch (e) {
      _snack('Reveal failed (wrong passphrase?): $e');
    }
  }

  Future<void> _exportWallet() async {
    final entered = await showDialog<String>(
      context: context,
      builder: (ctx) => const _PassphrasePrompt(
        title: 'Export wallet details',
        body: 'This reveals your unified address and VIEWING key. Anyone '
            'with the viewing key can see every incoming transaction to '
            'this wallet. Keep it private.',
        action: 'Reveal details',
      ),
    );
    if (entered == null || entered.isEmpty) return;
    try {
      final b = await WalletService.exportBundle(passphrase: entered);
      if (!mounted) return;
      setState(() {
        _exportAddress = b.unifiedAddress;
        _exportViewKey = b.viewingKey;
      });
    } catch (e) {
      _snack('Export failed (wrong passphrase?): $e');
    }
  }

  Widget _torPill() {
    // Shared with Home (tor_status.dart), so the two pills can never drift
    // apart in wording or colour again.
    final (label, color) = torPillLabel(_torSummary?.state);
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 4),
      decoration: BoxDecoration(
        color: color.withValues(alpha: 0.15),
        borderRadius: BorderRadius.circular(999),
        border: Border.all(color: color),
      ),
      child: Text(label,
          style: TextStyle(
              color: color, fontSize: 12, fontWeight: FontWeight.w600)),
    );
  }

  @override
  Widget build(BuildContext context) {
    final detailColor = (_torSummary?.state == TorState.error ||
            _torSummary?.state == TorState.blocked)
        ? Colors.redAccent
        : Colors.white70;
    final torDetail =
        _torBusy ? 'Applying...' : (_torSummary?.detail ?? 'Checking Tor...');

    return Scaffold(
      appBar: AppBar(title: const Text('Settings')),
      body: SingleChildScrollView(
        padding: const EdgeInsets.all(20),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            const Text('Changes take effect and save as you make them.',
                style: TextStyle(color: Colors.white54, fontSize: 12)),
            if (_flash != null) ...[
              const SizedBox(height: 8),
              Text(_flash!,
                  style: const TextStyle(
                      color: Colors.greenAccent, fontSize: 12)),
            ],
            const SizedBox(height: 16),
            const Text('Privacy',
                style: TextStyle(color: Colors.white70, fontSize: 12)),
            const SizedBox(height: 8),
            SwitchListTile(
              title: const Text('Route through Tor (recommended)'),
              subtitle: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  _torPill(),
                  const SizedBox(height: 6),
                  Text(torDetail,
                      style: TextStyle(color: detailColor, fontSize: 12)),
                ],
              ),
              value: _torOn,
              onChanged: _torBusy ? null : _setTor,
            ),
            const SizedBox(height: 24),
            const Text('Node',
                style: TextStyle(color: Colors.white70, fontSize: 12)),
            const SizedBox(height: 8),

            // ---- Sync source ----------------------------------------------
            // Shown only where a hosted indexer exists (Zecnero Mainnet, experimental).
            if (_indexerHosted) ...[
              SwitchListTile(
                title: const Text('Sync from Qevranta indexer'),
                subtitle: const Text(
                    'Experimental. Downloads blocks over Tor from the Qevranta indexer '
                    'instead of your node. Your node still checks the chain tip and sends transactions.'),
                value: _indexerOn,
                onChanged: _indexerBusy ? null : _setIndexer,
              ),
              ListTile(
                title: const Text('Indexer address'),
                subtitle: Text(_indexerUrl.isEmpty
                    ? 'Qevranta indexer'
                    : _indexerUrl),
                trailing: const Icon(Icons.edit_outlined, size: 20),
                onTap: _editIndexerUrl,
              ),
            ],
            const SizedBox(height: 16),

            // ---- Node directory ----------------------------------------
            // Presets first, then the user's custom nodes, filtered by the
            // network of the open wallet. Every entry applies through the same
            // applyNodeUrl path as the manual field, so the killswitch and the
            // onion-with-Tor-off refusal cover both.
            ...nodeDirectory(_network, coin: _coin).map((entry) {
              final selected = entry.url == _urlCtrl.text.trim();
              final isOnion = entry.url.toLowerCase().contains('.onion');
              return Card(
                color: kCard,
                margin: const EdgeInsets.only(bottom: 8),
                child: ListTile(
                  leading: Icon(
                    selected ? Icons.radio_button_checked : Icons.radio_button_off,
                    color: selected ? Colors.greenAccent : Colors.white54,
                  ),
                  title: Text(entry.name,
                      style: const TextStyle(fontWeight: FontWeight.w600)),
                  subtitle: Text(
                    isOnion ? '${entry.hostLabel}  •  via Tor' : entry.hostLabel,
                    style: const TextStyle(fontSize: 11),
                  ),
                  trailing: entry.isPreset
                      ? null
                      : IconButton(
                          icon: const Icon(Icons.delete_outline, size: 20),
                          tooltip: 'Remove from the directory',
                          onPressed: () => _removeCustomNode(entry),
                        ),
                  onTap: () => _selectNode(entry),
                ),
              );
            }),
            const SizedBox(height: 4),
            OutlinedButton.icon(
              onPressed: _addCustomNode,
              icon: const Icon(Icons.add, size: 18),
              label: const Text('Add a custom node'),
            ),
            const SizedBox(height: 8),
            Text(
              'The default node for $_network (${CoinCaps.of(_coin).name}) is used when no URL is set. '
              'Onion nodes route through Tor only.',
              style: const TextStyle(color: Colors.white54, fontSize: 11),
            ),
            const SizedBox(height: 8),

            // Manual entry stays available: power users, new nodes before
            // they are presets. Same Apply-to-save rule as before.
            TextField(
              controller: _urlCtrl,
              decoration: const InputDecoration(
                labelText: 'Node URL (manual entry)',
                hintText: 'http://<your-node>.onion:9090',
                helperText:
                    'Uses the Tor setting above. Press Apply to save this URL.',
              ),
            ),
            const SizedBox(height: 8),
            _nodeBusy
                ? const Center(child: CircularProgressIndicator())
                : Row(
                    mainAxisAlignment: MainAxisAlignment.spaceEvenly,
                    children: [
                      Expanded(
                        child: Padding(
                          padding: const EdgeInsets.only(right: 6),
                          child: FilledButton(
                            onPressed: _applyNode,
                            child: const Text('Apply URL'),
                          ),
                        ),
                      ),
                      Expanded(
                        child: Padding(
                          padding: const EdgeInsets.only(left: 6),
                          child: OutlinedButton(
                            onPressed: _nodeBusy ? null : _clearNode,
                            child: const Text('Use default'),
                          ),
                        ),
                      ),
                    ],
                  ),
            const SizedBox(height: 24),
            // ZMR only: mining payouts and coinbase auto-shield are Zecnero features.
            if (CoinCaps.of(_coin).miningCoinbase) ...[
              SwitchListTile(
                title: const Text('Auto-shield coinbase'),
                subtitle: const Text(
                    'Shield mining payouts after each sync so they become spendable'),
                value: _autoShield,
                onChanged: _setAutoShield,
              ),
              const SizedBox(height: 24),
            ],

            // ---- Mining -------------------------------------------------
            if (CoinCaps.of(_coin).miningCoinbase) ...[
              const Text('Mining',
                  style: TextStyle(color: Colors.white70, fontSize: 12)),
              const SizedBox(height: 8),
              Card(
                color: kCard,
                margin: EdgeInsets.zero,
                child: Padding(
                  padding: const EdgeInsets.all(12),
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      const Row(
                        children: [
                          Icon(Icons.construction, size: 16,
                              color: Colors.orangeAccent),
                          SizedBox(width: 6),
                          Text('Mining payout address',
                              style: TextStyle(fontWeight: FontWeight.w600)),
                        ],
                      ),
                      const SizedBox(height: 6),
                      const Text(
                        'For block rewards from mining pools ONLY. Zecnero '
                        'payments between people are shielded and go to the '
                        'address on the Receive screen - never to this one.',
                        style: TextStyle(color: Colors.white54, fontSize: 11),
                      ),
                      const SizedBox(height: 10),
                      if (_miningAddress.isEmpty)
                        Center(
                          child: _miningBusy
                              ? const CircularProgressIndicator()
                              : FilledButton.tonal(
                                  onPressed: _loadMiningAddress,
                                  child: const Text('Show payout address'),
                                ),
                        )
                      else ...[
                        RevealText(data: _miningAddress),
                        const SizedBox(height: 8),
                        Row(
                          mainAxisAlignment: MainAxisAlignment.spaceBetween,
                          children: [
                            TextButton.icon(
                              icon: const Icon(Icons.copy, size: 16),
                              label: const Text('Copy'),
                              onPressed: () async {
                                await ClipboardGuard.copy(_miningAddress);
                                _flashSaved(
                                    'Copied - clears from the clipboard in 45s.');
                              },
                            ),
                            TextButton.icon(
                              icon: const Icon(Icons.refresh, size: 16),
                              label: const Text('Reload'),
                              onPressed:
                                  _miningBusy ? null : _loadMiningAddress,
                            ),
                          ],
                        ),
                      ],
                    ],
                  ),
                ),
              ),
              const SizedBox(height: 24),
            ],
            FilledButton.tonal(
              onPressed: _exportWallet,
              child:
                  const Text('Export wallet details (address + viewing key)'),
            ),
            const SizedBox(height: 8),
            FilledButton.tonal(
              onPressed: _revealSeed,
              child: const Text('Reveal seed phrase'),
            ),
            if (_exportAddress.isNotEmpty) ...[
              const SizedBox(height: 16),
              const Text('Unified address',
                  style: TextStyle(color: Colors.white70, fontSize: 12)),
              RevealText(data: _exportAddress),
              const SizedBox(height: 12),
              const Text('Viewing key (private)',
                  style: TextStyle(color: Colors.white70, fontSize: 12)),
              RevealText(data: _exportViewKey),
            ],
            if (_exportSeed.isNotEmpty) ...[
              const SizedBox(height: 16),
              const Text('Seed phrase (private)',
                  style: TextStyle(color: Colors.white70, fontSize: 12)),
              RevealText(data: _exportSeed),
              // The seed is held in Dart only while shown: it can be dropped at once.
              TextButton(
                onPressed: () => setState(() => _exportSeed = ''),
                child: const Text('Hide seed phrase'),
              ),
            ],
            const SizedBox(height: 24),
            if (DeviceLock.supported) ...[
              SwitchListTile(
                title: const Text('Require device unlock'),
                subtitle: const Text(
                    'Ask for your PIN, pattern, or password after the app has been in the background for 60 seconds'),
                value: _deviceLockOn,
                onChanged: _setDeviceLock,
              ),
              const SizedBox(height: 24),
            ],
            SwitchListTile(
              title: const Text('Require wallet passphrase to send'),
              subtitle: Text(DeviceLock.supported
                  ? 'On: sending asks for your wallet passphrase. Off: sending asks for your PIN, pattern, or password instead.'
                  : 'Sending asks for your wallet passphrase.'),
              value: _sendRequirePassphrase,
              onChanged: _setSendRequirePassphrase,
            ),
            const SizedBox(height: 24),
            const Text('Backup',
                style: TextStyle(color: Colors.white70, fontSize: 12)),
            const SizedBox(height: 8),
            FilledButton.tonal(
              onPressed: _openBackup,
              child: const Text('Create encrypted backup file'),
            ),
            const SizedBox(height: 24),
            const Text('Rescan',
                style: TextStyle(color: Colors.white70, fontSize: 12)),
            const SizedBox(height: 8),
            TextField(
              controller: _rescanCtrl,
              keyboardType: TextInputType.number,
              decoration: const InputDecoration(
                labelText: 'Start block (empty = current birthday)',
                hintText: 'e.g. 52063',
              ),
            ),
            const SizedBox(height: 8),
            FilledButton(
                onPressed: _rescan, child: const Text('Rescan from block')),
          ],
        ),
      ),
    );
  }
}

/// Asks for the wallet passphrase before a secret is shown. The controller belongs to this
/// widget, so it is disposed with the dialog's own element, after the dialog has gone.
class _PassphrasePrompt extends StatefulWidget {
  final String title;
  final String body;
  final String action;

  const _PassphrasePrompt({
    required this.title,
    required this.body,
    required this.action,
  });

  @override
  State<_PassphrasePrompt> createState() => _PassphrasePromptState();
}

class _PassphrasePromptState extends State<_PassphrasePrompt> {
  final _passCtrl = TextEditingController();

  @override
  void dispose() {
    _passCtrl.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      title: Text(widget.title),
      content: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Text(
            widget.body,
            style: const TextStyle(color: Colors.white70, fontSize: 12),
          ),
          const SizedBox(height: 12),
          TextField(
            controller: _passCtrl,
            obscureText: true,
            decoration: const InputDecoration(
              labelText: 'Wallet passphrase',
              border: OutlineInputBorder(),
            ),
          ),
        ],
      ),
      actions: [
        TextButton(
            onPressed: () => Navigator.pop(context),
            child: const Text('Cancel')),
        FilledButton(
            onPressed: () => Navigator.pop(context, _passCtrl.text),
            child: Text(widget.action)),
      ],
    );
  }
}
import 'dart:async';
import 'package:material_ui/material_ui.dart';
import '../services/device_lock.dart';
import '../services/wallet_service.dart';
import '../services/wallet_store.dart';
import '../widgets/reveal.dart';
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
  String? _flash;
  Timer? _flashTimer;
  Timer? _poll;

  bool _autoShield = true;
  bool _deviceLockOn = false;

  String _exportAddress = '';
  String _exportViewKey = '';

  @override
  void initState() {
    super.initState();
    final cfg = NodeStore.load();
    _torOn = cfg.useTor;
    _urlCtrl.text = cfg.url ?? '';
    _autoShield = AutoShieldStore.load().enabled;
    _deviceLockOn = DeviceLock.instance.enabled;
    _refreshTor();
    _poll = Timer.periodic(const Duration(seconds: 2), (_) => _refreshTor());
  }

  @override
  void dispose() {
    _poll?.cancel();
    _flashTimer?.cancel();
    _urlCtrl.dispose();
    _rescanCtrl.dispose();
    super.dispose();
  }

  Future<void> _refreshTor() async {
    final s = await WalletService.torSummary();
    if (mounted) setState(() => _torSummary = s);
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
    if (text.isNotEmpty &&
        !(text.startsWith('http://') || text.startsWith('https://'))) {
      _snack('The node URL must start with http:// or https://');
      return;
    }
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

  void _setAutoShield(bool v) {
    setState(() => _autoShield = v);
    try {
      AutoShieldStore.save(AutoShieldConfig(enabled: v));
      _flashSaved(v ? 'Auto-shield is on. Saved.' : 'Auto-shield is off. Saved.');
    } catch (e) {
      _snack('Could not save auto-shield: $e');
    }
  }

  Future<void> _setDeviceLock(bool on) async {
    final err = await DeviceLock.instance.setEnabled(on);
    if (!mounted) return;
    setState(() => _deviceLockOn = DeviceLock.instance.enabled);
    if (err != null) _snack(err);
  }

  void _openBackup() {
    Navigator.push(
        context, MaterialPageRoute(builder: (_) => const BackupScreen()));
  }

  Future<void> _rescan() async {
    final text = _rescanCtrl.text.trim();
    final height = text.isEmpty ? null : int.tryParse(text);
    if (text.isNotEmpty && height == null) {
      _snack('Enter a valid block height.');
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

  Future<void> _exportWallet() async {
    final passCtrl = TextEditingController();
    final entered = await showDialog<String>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: const Text('Export wallet details'),
        content: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            const Text(
              'This reveals your unified address and VIEWING key. Anyone '
              'with the viewing key can see every incoming transaction to '
              'this wallet. Keep it private.',
              style: TextStyle(color: Colors.white70, fontSize: 12),
            ),
            const SizedBox(height: 12),
            TextField(
              controller: passCtrl,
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
              onPressed: () => Navigator.pop(ctx),
              child: const Text('Cancel')),
          FilledButton(
              onPressed: () => Navigator.pop(ctx, passCtrl.text),
              child: const Text('Reveal details')),
        ],
      ),
    );
    passCtrl.dispose();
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

  (String, Color) _pillLabel() {
    return switch (_torSummary?.state) {
      TorState.connected => ('Connected', Colors.greenAccent),
      TorState.connecting => ('Connecting', Colors.amberAccent),
      TorState.off => ('Off', Colors.orangeAccent),
      TorState.blocked => ('Blocked', Colors.redAccent),
      TorState.error => ('Error', Colors.redAccent),
      null => ('Checking', Colors.white54),
    };
  }

  Widget _torPill() {
    final (label, color) = _pillLabel();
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
            TextField(
              controller: _urlCtrl,
              decoration: const InputDecoration(
                labelText: 'Node URL (empty = default for the network)',
                hintText: 'http://<your-node>.onion:9090',
                helperText:
                    'Uses the Tor setting above. Press Apply to save this URL.',
              ),
            ),
            const SizedBox(height: 8),
            _nodeBusy
                ? const Center(child: CircularProgressIndicator())
                : FilledButton(
                    onPressed: _applyNode,
                    child: const Text('Apply node URL'),
                  ),
            const SizedBox(height: 24),
            SwitchListTile(
              title: const Text('Auto-shield coinbase'),
              subtitle: const Text(
                  'Shield mining payouts after each sync so they become spendable'),
              value: _autoShield,
              onChanged: _setAutoShield,
            ),
            const SizedBox(height: 24),
            FilledButton.tonal(
              onPressed: _exportWallet,
              child:
                  const Text('Export wallet details (address + viewing key)'),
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
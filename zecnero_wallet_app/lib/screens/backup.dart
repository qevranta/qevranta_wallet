import 'package:material_ui/material_ui.dart';

import '../services/backup_file.dart';
import '../services/security.dart';

/// Minimum length for the backup passphrase. The UI recommends much longer.
const int kMinBackupPassphrase = 12;

const Color _card = Color(0xFF1A1A22);

/// Creates an encrypted backup file of the open wallet's seed.
class BackupScreen extends StatefulWidget {
  const BackupScreen({super.key});

  @override
  State<BackupScreen> createState() => _BackupScreenState();
}

class _BackupScreenState extends State<BackupScreen> {
  final _walletPass = TextEditingController();
  final _backupPass = TextEditingController();
  final _backupPass2 = TextEditingController();
  bool _busy = false;
  String _err = '';

  @override
  void dispose() {
    _walletPass.dispose();
    _backupPass.dispose();
    _backupPass2.dispose();
    super.dispose();
  }

  String? _validate() {
    final wp = _walletPass.text;
    final bp = _backupPass.text;
    if (wp.isEmpty) return 'Enter your wallet passphrase.';
    if (bp.length < kMinBackupPassphrase) {
      return 'The backup passphrase must be at least $kMinBackupPassphrase characters.';
    }
    if (bp != _backupPass2.text) return 'The two backup passphrases do not match.';
    if (bp == wp) {
      return 'Use a backup passphrase that differs from your wallet passphrase.';
    }
    return null;
  }

  Future<void> _save() async {
    final problem = _validate();
    if (problem != null) {
      setState(() => _err = problem);
      return;
    }
    setState(() {
      _busy = true;
      _err = '';
    });
    try {
      final saved = await SystemUi.run(() => BackupFile.save(
            walletPassphrase: _walletPass.text,
            backupPassphrase: _backupPass.text,
          ));
      if (!mounted) return;
      if (saved) {
        ScaffoldMessenger.of(context).showSnackBar(const SnackBar(
            content: Text('Backup saved. Keep it away from this device.')));
        Navigator.of(context).pop();
      } else {
        setState(() => _err = 'Backup cancelled. Nothing was saved.');
      }
    } catch (e) {
      if (mounted) setState(() => _err = 'Backup failed: $e');
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(title: const Text('Encrypted backup')),
      body: SingleChildScrollView(
        padding: const EdgeInsets.all(20),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Container(
              padding: const EdgeInsets.all(16),
              decoration: BoxDecoration(
                  color: _card, borderRadius: BorderRadius.circular(12)),
              child: const Text(
                'This file holds your wallet recovery seed, encrypted with the '
                'backup passphrase below. It is a second copy of your seed, so '
                'treat it like one.\n\n'
                'Keep it away from this device. Anyone with the file and the '
                'backup passphrase can take your funds. Your seed phrase remains '
                'the primary recovery.',
                style: TextStyle(fontSize: 13, height: 1.4),
              ),
            ),
            const SizedBox(height: 20),
            TextField(
              controller: _walletPass,
              obscureText: true,
              decoration: const InputDecoration(
                labelText: 'Wallet passphrase',
                border: OutlineInputBorder(),
              ),
            ),
            const SizedBox(height: 12),
            TextField(
              controller: _backupPass,
              obscureText: true,
              decoration: const InputDecoration(
                labelText: 'Backup passphrase',
                border: OutlineInputBorder(),
              ),
            ),
            const SizedBox(height: 12),
            TextField(
              controller: _backupPass2,
              obscureText: true,
              decoration: const InputDecoration(
                labelText: 'Repeat backup passphrase',
                border: OutlineInputBorder(),
              ),
            ),
            const SizedBox(height: 8),
            Text(
              'Use a long, unique backup passphrase: several unrelated words is '
              'best. Minimum $kMinBackupPassphrase characters. A weak passphrase '
              'lets anyone who gets this file try to open it.',
              style: const TextStyle(color: Colors.white70, fontSize: 12),
            ),
            if (_err.isNotEmpty) ...[
              const SizedBox(height: 12),
              Text(_err, style: const TextStyle(color: Colors.redAccent)),
            ],
            const SizedBox(height: 20),
            if (_busy)
              const Center(child: CircularProgressIndicator())
            else
              FilledButton(
                onPressed: _save,
                child: const Text('Save encrypted backup'),
              ),
          ],
        ),
      ),
    );
  }
}
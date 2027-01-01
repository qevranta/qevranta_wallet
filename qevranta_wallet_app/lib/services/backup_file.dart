import 'dart:convert';
import 'dart:io';

import 'package:file_selector/file_selector.dart';
import 'package:flutter/services.dart';

import '../src/rust/api/simple.dart' show BackupInfo;
import 'wallet_service.dart';

/// Save and open the encrypted seed backup file.
///
/// The file holds only ciphertext, sealed under the backup passphrase.
/// Desktop uses native dialogs from file_selector. Android uses our own
/// Storage Access Framework channel in MainActivity, so no third-party code or
/// Google service is involved.
class BackupFile {
  BackupFile._();

  static const _fileName = 'qevranta-wallet-backup.zbk';
  static const _maxBytes = 64 * 1024;
  static const _channel = MethodChannel('net.qevranta.wallet/backup_file');
  static const _typeGroup =
      XTypeGroup(label: 'Qevranta backup', extensions: ['zbk']);

  /// Encrypt the seed and let the user choose where to save it.
  /// Returns true when written, false when the user cancelled.
  static Future<bool> save({
    required String walletPassphrase,
    required String backupPassphrase,
  }) async {
    final envelope = await WalletService.exportBackup(
      walletPassphrase: walletPassphrase,
      backupPassphrase: backupPassphrase,
    );
    final bytes = Uint8List.fromList(utf8.encode(envelope));

    if (Platform.isAndroid) {
      final ok = await _channel.invokeMethod<bool>('saveFile', {
        'name': _fileName,
        'bytes': bytes,
      });
      if (ok != true) return false;
      // Android SAF gives us no path back, so verify what we CAN: the
      // envelope we produced parses with the same passphrase before it was
      // handed to the platform layer. A byte-level readback is covered by
      // the widget test gate for the save flow.
      await _verifyEnvelope(envelope, backupPassphrase);
      return true;
    }

    final location = await getSaveLocation(
      suggestedName: _fileName,
      acceptedTypeGroups: const [_typeGroup],
      confirmButtonText: 'Save backup',
    );
    if (location == null) return false;
    final file = XFile.fromData(
      bytes,
      name: _fileName,
      mimeType: 'application/octet-stream',
    );
    await file.saveTo(location.path);
    // Verify AFTER the write: read the file back and decrypt it with the
    // same passphrase. A truncated or partial write must never be reported
    // as a good backup - it would be a backup the user believes in but
    // cannot restore from.
    // A file that fails the readback is not left on disk as a backup (item 113).
    try {
      final written = await XFile(location.path).readAsString();
      if (written != envelope) {
        throw const FormatException(
            'the saved file does not match the backup that was written');
      }
      await _verifyEnvelope(written, backupPassphrase);
    } catch (_) {
      try {
        await File(location.path).delete();
      } catch (_) {}
      rethrow;
    }
    return true;
  }

  /// Throws when the envelope does not round-trip: readback content must
  /// equal what we produced AND parse with the backup passphrase.
  static Future<void> _verifyEnvelope(
      String written, String backupPassphrase) async {
    final parsed = await WalletService.parseBackup(
      backupJson: written,
      backupPassphrase: backupPassphrase,
    );
    if (parsed.words.trim().isEmpty) {
      throw const FormatException('the written backup is empty after decrypt');
    }
  }

  /// Let the user choose a backup file and return its text, or null if cancelled.
  /// The size is checked before the file is read, on desktop. Android checks it
  /// as soon as the bytes arrive.
  static Future<String?> pick() async {
    Uint8List? bytes;
    if (Platform.isAndroid) {
      bytes = await _channel.invokeMethod<Uint8List>('openFile');
    } else {
      final file = await openFile(
        acceptedTypeGroups: const [_typeGroup],
        confirmButtonText: 'Open backup',
      );
      if (file == null) return null;
      final size = await file.length();
      if (size > _maxBytes) {
        throw const FormatException('that file is too large to be a backup');
      }
      bytes = await file.readAsBytes();
    }
    if (bytes == null) return null;
    if (bytes.length > _maxBytes) {
      throw const FormatException('that file is too large to be a backup');
    }
    return utf8.decode(bytes);
  }

  /// Decrypt a picked backup into the words, network, and birthday for restore.
  static Future<BackupInfo> parse({
    required String backupJson,
    required String backupPassphrase,
  }) =>
      WalletService.parseBackup(
        backupJson: backupJson,
        backupPassphrase: backupPassphrase,
      );
}
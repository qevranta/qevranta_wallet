import 'dart:convert';
import 'dart:io';

import 'package:file_selector/file_selector.dart';
import 'package:flutter/services.dart';

import '../src/rust/api/simple.dart';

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
    final envelope = await walletExportBackup(
      walletPassphrase: walletPassphrase,
      backupPassphrase: backupPassphrase,
    );
    final bytes = Uint8List.fromList(utf8.encode(envelope));

    if (Platform.isAndroid) {
      final ok = await _channel.invokeMethod<bool>('saveFile', {
        'name': _fileName,
        'bytes': bytes,
      });
      return ok ?? false;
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
    return true;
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
      walletParseBackup(
        backupJson: backupJson,
        backupPassphrase: backupPassphrase,
      );
}
import 'dart:convert';
import 'dart:io';
import 'dart:math';

import 'package:flutter/foundation.dart';
import 'package:path/path.dart' as p;
import 'package:path_provider/path_provider.dart';

/// Platform-aware app-data directory for wallet files.
///
/// Desktop: non-roaming per-user data (LOCALAPPDATA on Windows, XDG on Linux),
/// so key material never syncs across machines.
///
/// Mobile: the app-private support directory. The lookup is asynchronous, so it
/// is resolved once by [init] at boot.
///
/// Fails closed: a missing location throws. Nothing falls back to the working
/// directory, and reading mobile paths before [init] throws.
class AppPaths {
  AppPaths._();

  static String? _mobileSupportDir;

  /// The per-coin wallet storage root for the platform, or null when the data
  /// location cannot be resolved (missing env var on desktop). Used by the
  /// storage-rename migration.
  static String? _dataBaseDir() {
    if (Platform.isAndroid || Platform.isIOS) {
      return _mobileSupportDir;
    }
    if (Platform.isWindows) {
      return Platform.environment['LOCALAPPDATA'];
    }
    if (Platform.isMacOS) {
      final home = Platform.environment['HOME'];
      return (home == null || home.isEmpty)
          ? null
          : p.join(home, 'Library', 'Application Support');
    }
    if (Platform.isLinux) {
      final xdg = Platform.environment['XDG_DATA_HOME'];
      if (xdg != null && xdg.isNotEmpty) return xdg;
      final home = Platform.environment['HOME'];
      return (home == null || home.isEmpty) ? null : p.join(home, '.local', 'share');
    }
    return null;
  }

  /// Pre-rename storage folder name (one flat folder shared by every wallet).
  static const String _legacyFolder = 'zecnero_wallet';

  /// Current storage folder name.
  static const String _folderName = 'qevranta_wallets';

  /// Move an existing `zecnero_wallet` folder to `qevranta_wallets` once.
  ///
  /// Runs at boot before any path is read. The rule is all-or-nothing:
  ///  - nothing at the old path: nothing to do (fresh install);
  ///  - new folder missing, old folder present: rename it;
  ///  - both present: leave both (never merge or delete wallets);
  ///  - rename fails (cross-device, permissions): leave the old folder and
  ///    log; `walletDir` keeps using the new path only, so the error is
  ///    visible immediately rather than silently showing an empty list.
  static void _migrateLegacyFolder() {
    final base = _dataBaseDir();
    if (base == null) return;
    final oldDir = p.join(base, _legacyFolder);
    final newDir = p.join(base, _folderName);
    final oldExists = Directory(oldDir).existsSync();
    final newExists = Directory(newDir).existsSync();
    if (!oldExists || newExists) {
      // The folder was already renamed on an earlier launch (or there was
      // nothing to rename). Still rewrite stale index paths: `wallets.json`
      // stores absolute paths, so an entry saved before the rename would
      // point at the old folder and the same wallet would show twice (the
      // stale entry kept, plus the orphan re-discovered under the new path).
      if (newExists) _rewriteIndexPaths(oldDir, newDir);
      return;
    }
    try {
      Directory(oldDir).renameSync(newDir);
      _rewriteIndexPaths(oldDir, newDir);
    } catch (e) {
      if (kDebugMode) debugPrint('wallet folder migration failed: $e');
    }
  }

  /// Rewrite `wallets.json` entries whose absolute path starts with [oldDir]
  /// so they point at [newDir] instead. Reads/writes the file directly (this
  /// runs before WalletStore is used). A missing or unreadable index is left
  /// alone: orphan discovery rebuilds it.
  static void _rewriteIndexPaths(String oldDir, String newDir) {
    try {
      final idx = File(p.join(newDir, 'wallets.json'));
      if (!idx.existsSync()) return;
      final raw = idx.readAsStringSync();
      final list = jsonDecode(raw) as List;
      var changed = false;
      for (var i = 0; i < list.length; i++) {
        final e = list[i] as Map<String, dynamic>;
        final wpath = e['path'] as String?;
        if (wpath == null) continue;
        if (p.isWithin(oldDir, wpath)) {
          e['path'] = p.join(newDir, p.relative(wpath, from: oldDir));
          changed = true;
        }
      }
      if (changed) {
        idx.writeAsStringSync(const JsonEncoder.withIndent('  ').convert(list));
      }
    } catch (e) {
      if (kDebugMode) debugPrint('wallets.json path rewrite failed: $e');
    }
  }

  /// Wallet names become file names, so they are restricted to a safe set.
  static const String nameRule =
      'Use 1 to 40 letters, digits, spaces, hyphens or underscores. Start and end with a letter or digit.';

  static final RegExp _namePattern =
      RegExp(r'^[A-Za-z0-9]([A-Za-z0-9 _-]{0,38}[A-Za-z0-9])?$');

  /// Resolve the mobile support directory. Call once in main(), after
  /// RustLib.init() and before any wallet or Tor work. A no-op on desktop.
  static Future<void> init() async {
    if (Platform.isAndroid || Platform.isIOS) {
      final dir = await getApplicationSupportDirectory();
      _mobileSupportDir = dir.path;
    }
    _migrateLegacyFolder();
  }

  /// True when [name] is safe to use as a wallet file name on every platform.
  static bool isValidWalletName(String name) =>
      _namePattern.hasMatch(name) && !_isReservedWindowsName(name);

  static bool _isReservedWindowsName(String name) {
    final upper = name.toUpperCase();
    return const {'CON', 'PRN', 'AUX', 'NUL'}.contains(upper) ||
        RegExp(r'^(COM|LPT)[1-9]$').hasMatch(upper);
  }

  static String get walletDir {
    if (Platform.isAndroid || Platform.isIOS) {
      final base = _mobileSupportDir;
      if (base == null) {
        throw StateError('AppPaths.init() must complete before wallet access');
      }
      return p.join(base, _folderName);
    }
    if (Platform.isWindows) {
      return p.join(_requireEnv('LOCALAPPDATA'), _folderName);
    }
    if (Platform.isMacOS) {
      return p.join(_requireEnv('HOME'), 'Library', 'Application Support',
          _folderName);
    }
    if (Platform.isLinux) {
      final xdg = Platform.environment['XDG_DATA_HOME'];
      final base = (xdg != null && xdg.isNotEmpty)
          ? xdg
          : p.join(_requireEnv('HOME'), '.local', 'share');
      return p.join(base, _folderName);
    }
    throw StateError('wallet storage is not supported on this platform');
  }

  static String _requireEnv(String key) {
    final value = Platform.environment[key];
    if (value == null || value.isEmpty) {
      throw StateError(
          '$key is not set; refusing to store wallets in the working directory');
    }
    return value;
  }

  static String walletPath(String name) {
    _checkName(name);
    return p.join(walletDir, '$name.wallet');
  }

  /// A wallet that has not been verified yet. Its name does not end in
  /// .wallet, so the wallet list never shows it.
  static String pendingWalletPath(String name) {
    _checkName(name);
    return p.join(walletDir, '$name.wallet.pending');
  }

  static void _checkName(String name) {
    if (!isValidWalletName(name)) {
      throw ArgumentError.value(name, 'name', nameRule);
    }
  }

  /// Removes a wallet file, its lock file and any transient siblings.
  ///
  /// Best-effort wipe, NOT a secure erase:
  ///  - before unlinking, the file is overwritten with random bytes and
  ///    flushed, which on a spinning disk reaches the same blocks and shortens
  ///    the time a stale copy lingers on solid-state media;
  ///  - flash storage (phones, SSDs) and copy-on-write filesystems (APFS,
  ///    Btrfs, ZFS, Windows VSS) may keep the old blocks, so the bytes can
  ///    outlive the delete.
  /// The wallet file is encrypted at rest (Argon2id -> XChaCha20-Poly1305)
  /// and the passphrase is only in memory, so surviving bytes are ciphertext.
  ///
  /// The swap sidecar `swaps.enc` is SHARED by every wallet in the directory
  /// (see `swap::sidecar_path`), so it is deliberately left alone here: one
  /// wallet's delete must never remove another wallet's swap records.
  static void deleteWalletFiles(String path) {
    for (final f in [File(path), File('$path.lock'), File('$path.pending'), File('$path.tmp')]) {
      try {
        if (!f.existsSync()) continue;
        // Overwrite with random bytes before unlinking (best effort; see above).
        final len = f.lengthSync();
        if (len > 0) {
          final rnd = Random.secure();
          final buf = Uint8List(len);
          for (var i = 0; i < len; i++) {
            buf[i] = rnd.nextInt(256);
          }
          // Open for write (truncates), write the same number of random bytes
          // back, flush, then unlink. On an HDD the same blocks are rewritten;
          // on flash the old blocks may survive (see the doc comment).
          final raf = f.openSync(mode: FileMode.write);
          try {
            raf.writeFromSync(buf);
            raf.flushSync();
          } finally {
            raf.closeSync();
          }
        }
        f.deleteSync();
      } catch (_) {
        // Best effort: a file that cannot be removed is reported by the caller
        // when it tries to create the wallet again.
      }
    }
  }

  /// Writes through a temporary file, so an interrupted write cannot leave a
  /// half-written store behind.
  ///
  /// The temp name is unique per call (pid + counter), so two writers racing on
  /// the same target cannot share one `.tmp` and clobber each other's bytes.
  static int _tmpSeq = 0;

  static void writeAtomic(File target, String body) {
    target.parent.createSync(recursive: true);
    final tmp = File('${target.path}.${pid}_${_tmpSeq++}.tmp');
    try {
      tmp.writeAsStringSync(body, flush: true);
      tmp.renameSync(target.path);
    } catch (_) {
      try {
        if (tmp.existsSync()) tmp.deleteSync();
      } catch (_) {}
      rethrow;
    }
  }
}
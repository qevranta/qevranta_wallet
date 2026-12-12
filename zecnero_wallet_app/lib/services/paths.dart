import 'dart:io';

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
      return p.join(base, 'zecnero_wallet');
    }
    if (Platform.isWindows) {
      return p.join(_requireEnv('LOCALAPPDATA'), 'zecnero_wallet');
    }
    if (Platform.isMacOS) {
      return p.join(_requireEnv('HOME'), 'Library', 'Application Support',
          'zecnero_wallet');
    }
    if (Platform.isLinux) {
      final xdg = Platform.environment['XDG_DATA_HOME'];
      final base = (xdg != null && xdg.isNotEmpty)
          ? xdg
          : p.join(_requireEnv('HOME'), '.local', 'share');
      return p.join(base, 'zecnero_wallet');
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

  /// Removes a wallet file and its lock file. Missing files are fine.
  static void deleteWalletFiles(String path) {
    for (final f in [File(path), File('$path.lock')]) {
      try {
        if (f.existsSync()) f.deleteSync();
      } catch (_) {
        // Best effort: a file that cannot be removed is reported by the caller
        // when it tries to create the wallet again.
      }
    }
  }

  /// Writes through a temporary file, so an interrupted write cannot leave a
  /// half-written store behind.
  static void writeAtomic(File target, String body) {
    target.parent.createSync(recursive: true);
    final tmp = File('${target.path}.tmp');
    tmp.writeAsStringSync(body, flush: true);
    tmp.renameSync(target.path);
  }
}
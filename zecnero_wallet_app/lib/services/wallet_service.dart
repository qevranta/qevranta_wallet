import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart' show kDebugMode;
import 'package:path/path.dart' as p;
import 'package:path_provider/path_provider.dart';

import '../src/rust/api/simple.dart';
import 'wallet_store.dart';

/// What the Settings screen and the killswitch show for Tor routing.
enum TorState { off, connecting, connected, blocked, error }

/// A state plus one plain sentence for the user.
class TorSummary {
  final TorState state;
  final String detail;
  const TorSummary(this.state, this.detail);
}

/// Thrown when the killswitch refuses a network operation. The message is
/// written for the user and can be shown as it is.
class KillswitchException implements Exception {
  final String message;
  const KillswitchException(this.message);

  @override
  String toString() => message;
}

/// True when a node URL is an onion address. Such a node works only through Tor.
bool _isOnion(String? url) =>
    url != null && url.toLowerCase().contains('.onion');

/// The single Dart-facing wrapper over the generated FFI bindings.
/// This is the TRANSPORT SEAM: node selection, Tor routing and the killswitch
/// gate all live here, so no screen can reach the network around them.
class WalletService {
  const WalletService._();

  // ---- Tor / node routing ----

  /// Path to the arti binary. Resolution order:
  ///   1. bundled next to the running app executable (release layout)
  ///   2. `ZECNERO_ARTI_BIN` override, debug builds only
  ///   3. `arti`, which startTor then refuses on desktop
  static String get defaultArtiBin {
    final exeDir = p.dirname(Platform.resolvedExecutable);
    final bundled = p.join(exeDir, Platform.isWindows ? 'arti.exe' : 'arti');
    if (File(bundled).existsSync()) return bundled;
    if (kDebugMode) {
      final env = Platform.environment['ZECNERO_ARTI_BIN'];
      if (env != null && env.isNotEmpty && File(env).existsSync()) return env;
    }
    return 'arti';
  }

  /// Desktop: refuses to start when the binary is missing, so the message names
  /// the real cause instead of a generic spawn failure.
  static Future<String> startTor({String? artiBin}) async {
    final bin = artiBin ?? defaultArtiBin;
    if (!Platform.isAndroid && !File(bin).existsSync()) {
      throw StateError(
          'the Tor client (${p.basename(bin)}) is missing from the app folder. '
          'Reinstall the wallet.');
    }
    return initTor(artiBin: bin);
  }

  static Future<String> torStatus() => torPhase();

  static Future<String> stopTorClient() => stopTor();

  /// The Tor setting the Rust side last accepted. Null until the first
  /// configure. Null is treated as Tor on, so nothing leaks during boot.
  static bool? _appliedUseTor;

  /// Last boot-time or Tor-start failure. While set, traffic is blocked.
  static String? _configError;

  /// url = null means "default public node for the network".
  static Future<String> configureNode({String? url, required bool useTor}) =>
      setNode(url: url, useTor: useTor);

  /// Applies a node selection to Rust. Returns an error message, or null.
  static Future<String?> _applyRust({String? url, required bool useTor}) async {
    try {
      await configureNode(url: url, useTor: useTor);
      _appliedUseTor = useTor;
      return null;
    } catch (e) {
      return '$e';
    }
  }

  /// Boot-time variant. Records a failure so the killswitch blocks.
  static Future<void> _configure({String? url, required bool useTor}) async {
    final err = await _applyRust(url: url, useTor: useTor);
    if (err != null && (err.contains('busy') || err.contains('syncing'))) {
      // Wallet is busy syncing or sending; this is a transient state, not a network failure.
      _configError = null;
    } else {
      _configError = err == null ? null : 'node setup failed: $err';
    }
  }

  // ---- Tor state, for the UI and the killswitch ----

  /// One answer for both the Settings status line and the killswitch.
  static Future<TorSummary> torSummary() async {
    final err = _configError;
    if (err != null) {
      return TorSummary(
          TorState.error, 'Network setup failed, so traffic is blocked. ($err)');
    }
    final wanted = NodeStore.load().useTor;
    final applied = _appliedUseTor ?? true;
    if (wanted != applied) {
      return const TorSummary(TorState.error,
          'A Tor change did not finish, so traffic is blocked. Set Tor again to fix it.');
    }
    if (!applied) {
      return const TorSummary(
          TorState.off, 'Off. The node sees your IP address.');
    }
    final s = await _torStatusSafe();
    if (s == 'connected') {
      return const TorSummary(
          TorState.connected, 'Connected. Traffic goes through Tor.');
    }
    if (s == 'stopped') {
      return const TorSummary(TorState.blocked,
          'Tor is not running, so traffic is blocked. Press Sync to start it.');
    }
    if (s.startsWith('failed')) {
      return const TorSummary(TorState.error,
          'Tor stopped or failed to start, so traffic is blocked. Press Sync to restart it.');
    }
    return TorSummary(TorState.connecting,
        'Connecting ($s). Traffic is blocked until Tor connects.');
  }

  /// Killswitch gate for the screens. Returns a blocking message, or null when
  /// traffic may go.
  static Future<String?> killswitchBlocked() async {
    final s = await torSummary();
    if (s.state == TorState.off || s.state == TorState.connected) return null;
    return 'Killswitch engaged. ${s.detail}';
  }

  /// Every method that talks to the node calls this first, so no screen can
  /// skip the killswitch.
  static Future<void> _requireRoute() async {
    final block = await killswitchBlocked();
    if (block != null) throw KillswitchException(block);
  }

  /// Starts Tor again when it should be on and has stopped or failed. Returns
  /// true when a start was requested. Never throws.
  static Future<bool> restartTorIfDown() async {
    try {
      final cfg = NodeStore.load();
      if (!cfg.useTor || _appliedUseTor != true) return false;
      final s = await _torStatusSafe();
      if (s != 'stopped' && !s.startsWith('failed')) return false;
      await startTor();
      // A start failure from earlier is cleared by a successful start. Other
      // errors, such as a node setup failure, are left alone.
      if (_configError?.startsWith('Tor did not') ?? false) {
        _configError = null;
      }
      unawaited(reapplyWhenConnected());
      return true;
    } catch (e) {
      _configError = 'Tor did not start: $e';
      return false;
    }
  }

  // ---- Tor boot orchestration ----

  /// Android only: hand the embedded Tor the app-private support directory.
  /// Must run before the first start: the Rust side stores it once.
  static Future<void> stageDatadir() async {
    if (!Platform.isAndroid) return;
    final dir = await getApplicationSupportDirectory();
    await torSetDatadir(path: dir.path);
  }

  /// Applies the saved setting at launch and when the app resumes. Never waits
  /// for bootstrap, so a slow cold start cannot delay the first frame.
  ///
  /// Fails closed: if the data directory or the node configuration cannot be
  /// set, the killswitch stays engaged.
  static Future<void> bootTor() async {
    final cfg = NodeStore.load();

    if (!cfg.useTor) {
      await _configure(url: cfg.url, useTor: false);
      // Release the runtime: a phone should not hold a client and a listening
      // port for a transport it is not using.
      try {
        if (await _torStatusSafe() != 'stopped') await stopTorClient();
      } catch (_) {}
      return;
    }

    try {
      await stageDatadir();
    } catch (e) {
      _configError = 'data directory unavailable: $e';
      return;
    }

    // Configure before starting: the wallet points at the placeholder port
    // (fail closed) until the real one exists.
    await _configure(url: cfg.url, useTor: true);

    final s = await _torStatusSafe();
    if (s == 'stopped' || s.startsWith('failed')) {
      try {
        await startTor();
      } catch (e) {
        _configError = 'Tor did not start: $e';
        return;
      }
      unawaited(reapplyWhenConnected());
    }
  }

  /// The one path for changing Tor routing. The Settings switch calls this.
  /// Order is chosen so that a failure leaves the more private state in force:
  ///   on:  route through Tor first, then save, then start Tor.
  ///   off: save first, then route direct, then stop Tor.
  /// An onion node cannot be turned off from Tor, so that change is refused
  /// before anything is saved.
  /// Returns a message to show, or null when the change is applied and saved.
  static Future<String?> setTorRouting(bool on) async {
    final cfg = NodeStore.load();

    if (!on && _isOnion(cfg.url)) {
      return 'Your node is a .onion address, which only works through Tor, so Tor stays on. Change the node URL first.';
    }

    if (on) {
      final err = await _applyRust(url: cfg.url, useTor: true);
      if (err != null) return 'Could not switch Tor on: $err';
      try {
        NodeStore.save(NodeConfig(url: cfg.url, useTor: true));
      } catch (e) {
        // Routing is already on and the saved setting is still off, so the
        // killswitch blocks until this is saved.
        return 'Could not save the Tor setting, so traffic stays blocked: $e';
      }
      _configError = null;
      try {
        await startTor();
      } catch (e) {
        _configError = 'Tor did not start: $e';
        return 'Tor did not start: $e';
      }
      unawaited(reapplyWhenConnected());
      return null;
    }

    try {
      NodeStore.save(NodeConfig(url: cfg.url, useTor: false));
    } catch (e) {
      return 'Could not save the Tor setting, so Tor stays on: $e';
    }
    final err = await _applyRust(url: cfg.url, useTor: false);
    if (err != null) {
      return 'Could not switch Tor off, so traffic stays blocked until you try again: $err';
    }
    _configError = null;
    try {
      await stopTorClient();
    } catch (_) {}
    return null;
  }

  /// Applies a node URL (empty = default for the network) with the current Tor
  /// setting, then saves it. An onion address is refused while Tor is off, and
  /// nothing is saved in that case. Returns a message, or null on success.
  static Future<String?> applyNodeUrl(String url) async {
    final cfg = NodeStore.load();
    final node = url.trim().isEmpty ? null : url.trim();
    if (!cfg.useTor && _isOnion(node)) {
      return 'Onion addresses only work through Tor. Turn Tor on first, then enter the address.';
    }
    final err = await _applyRust(url: node, useTor: cfg.useTor);
    if (err != null) return 'Node not applied: $err';
    _configError = null;
    try {
      NodeStore.save(NodeConfig(url: node, useTor: cfg.useTor));
    } catch (e) {
      return 'Node applied for this session, but not saved: $e';
    }
    return null;
  }

  /// Wait for the client to reach connected, then re-apply the node config.
  ///
  /// Waits as long as the Rust bootstrap runs, and stops early on a terminal
  /// state. Re-applies only on Android: desktop always uses the fixed 9052 port,
  /// so its configuration is already correct. Never throws.
  static Future<String> reapplyWhenConnected({
    Duration timeout = const Duration(minutes: 5),
  }) async {
    final cfg = NodeStore.load();
    if (!cfg.useTor) return 'off';

    final deadline = DateTime.now().add(timeout);
    var s = await _torStatusSafe();
    while (s != 'connected' &&
        s != 'stopped' &&
        !s.startsWith('failed') &&
        DateTime.now().isBefore(deadline)) {
      await Future<void>.delayed(const Duration(milliseconds: 500));
      s = await _torStatusSafe();
    }

    if (s == 'connected' && Platform.isAndroid) {
      await _configure(url: cfg.url, useTor: true);
    }
    return s;
  }

  static Future<String> _torStatusSafe() async {
    try {
      return await torStatus();
    } catch (_) {
      return 'failed';
    }
  }

  // ---- wallet operations ----

  static Future<String> create({
    required String path,
    required String passphrase,
    required String network,
  }) =>
      walletCreate(path: path, passphrase: passphrase, network: network);

  static Future<String> restore({
    required String path,
    required String passphrase,
    required String words,
    required String network,
    int? birthday,
  }) =>
      walletRestore(
        path: path,
        passphrase: passphrase,
        words: words,
        network: network,
        birthday: birthday,
      );

  static Future<String> open({
    required String path,
    required String passphrase,
  }) =>
      walletOpen(path: path, passphrase: passphrase);

  /// Locks the wallet: drops the Rust wallet from memory and returns the app
  /// to its locked state.
  static Future<String> close() => walletClose();

  static Future<String> unifiedAddress() => walletUnifiedAddress();

  /// A fresh unified receive address (per payment). Local, no network.
  static Future<String> receiveAddress() => walletReceiveAddress();

  /// Sync and balance. Needs the network, so the killswitch applies.
  static Future<WalletBalance> syncAndBalance() async {
    await _requireRoute();
    return walletSyncAndBalance();
  }

  static Future<ScanProgress> scanProgress() => walletScanProgress();

  static Future<SyncState> syncState() => walletSyncState();

  static Future<String> rescan({int? birthday}) =>
      walletRescan(birthday: birthday);

  /// Local transaction history (no network call).
  static Future<List<TxHistoryEntry>> history({int limit = 50}) =>
      walletHistory(limit: limit);

  /// Fee + inputs preview WITHOUT broadcasting. Local, no network.
  static Future<SendFeePreview> previewSend({
    required String to,
    required String amountZmr,
    String? memo,
  }) =>
      walletPreviewSend(to: to, amountZmr: amountZmr, memo: memo);

  /// Current spendable balance as a ZMR string (for Send Max). Local.
  static Future<String> spendable() => walletSpendable();

  /// Full key/address dump, gated by re-entering the wallet passphrase.
  /// Returns the bundle only if the passphrase confirms against the wallet's
  /// own KDF; otherwise throws. The caller (Settings) shows the confirm UI.
  static Future<ExportBundle> exportBundle({required String passphrase}) =>
      walletExportBundle(passphrase: passphrase);

  /// Broadcasts a payment. The killswitch applies, and it is checked again
  /// here, after the authorisation prompt the caller showed.
  static Future<String> send({
    required String to,
    required String amountZmr,
    String? memo,
  }) async {
    await _requireRoute();
    return walletSend(to: to, amountZmr: amountZmr, memo: memo);
  }

  /// Shields mined coinbase. Needs the network, so the killswitch applies.
  static Future<String> shield() async {
    await _requireRoute();
    return walletShield();
  }

  /// Confirm the wallet passphrase (desktop send re-authentication). Fails closed.
  static Future<bool> verifyPassphrase(String passphrase) async {
    try {
      return await walletVerifyPassphrase(passphrase: passphrase);
    } catch (_) {
      return false;
    }
  }

  static Future<String> formatZmr(BigInt zatoshis) =>
      formatZmrString(zatoshis: zatoshis);
}
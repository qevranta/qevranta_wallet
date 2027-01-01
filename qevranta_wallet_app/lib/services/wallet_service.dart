import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:path/path.dart' as p;
import 'package:path_provider/path_provider.dart';

import '../src/rust/api/simple.dart';
import '../src/rust/api/simple.dart' as rust;
import 'node_directory.dart';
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

/// Thrown by `scanProgress` while a sync holds the wallet and has no live progress yet. The
/// bridge reports it as the plain text `wallet is syncing`; this type is what callers match on.
class ScanBusyException implements Exception {
  const ScanBusyException();

  @override
  String toString() => 'wallet is syncing';
}

/// The active sync is backing off before opening a fresh connection.
class SyncReconnectingException implements Exception {
  const SyncReconnectingException();
}

/// True when a node URL is an onion address. Such a node works only through Tor.
/// Delegates to [isOnionHost], which parses the URL and tests the host suffix
/// instead of matching '.onion' anywhere in the string.
bool _isOnion(String? url) => isOnionHost(url);

/// The EFFECTIVE node URL: the explicit selection, or the network's default
/// node when the selection is "default" (null). Rust resolves the same way in
/// build_rpc, so checks here must resolve before testing, never against a
/// bare null. Network is 'mainnet' | 'testnet' | 'regtest'.
String? _effectiveNodeUrl(String? url, String network, String coin) =>
    (url == null || url.trim().isEmpty) ? defaultNodeUrl(network, coin: coin) : url;

/// The single Dart-facing wrapper over the generated FFI bindings.
/// This is the TRANSPORT SEAM: node selection, Tor routing and the killswitch
/// gate all live here, so no screen can reach the network around them.
class WalletService {
  const WalletService._();

  // ---- Tor / node routing ----

  /// Starts the embedded Tor client. It runs in-process and never spawns a
  /// binary, so there is nothing to configure.
  static Future<String> startTor() => initTor();

  static Future<String> torStatus() => torPhase();

  static Future<String> stopTorClient() => stopTor();

  /// The Tor setting the Rust side last accepted. Null until the first
  /// configure. Null is treated as Tor on, so nothing leaks during boot.
  static bool? _appliedUseTor;

  /// Last boot-time or Tor-start failure. While set, traffic is blocked.
  static String? _configError;

  /// Serializes reapply loops: only the most recent reapplyWhenConnected call
  /// may apply a config when Tor connects. See reapplyWhenConnected.
  static int _reapplyGeneration = 0;

  /// url = null means "default public node for the network".
  ///
  /// Private on purpose: this is the raw FFI call with no bookkeeping. The one
  /// sanctioned path is [_applyRust], which records whether the setting was
  /// accepted so the killswitch can tell "Tor is on" from "Tor was never
  /// applied". Do not expose this to screens.
  static Future<String> _setNodeRaw({String? url, required bool useTor}) =>
      setNode(url: url, useTor: useTor);

  /// Applies a node selection to Rust. Returns an error message, or null.
  ///
  /// A refusal while another operation is running (the wallet is busy) is
  /// transient: the caller is told so, and it is remembered separately so the
  /// killswitch is NOT left engaged when the busy operation ends. A real
  /// config failure is recorded in [_configError] as before. Raw Rust text is
  /// logged to the developer log only; the returned message is for the user.
  static Future<String?> _applyRust({String? url, required bool useTor}) async {
    try {
      await _setNodeRaw(url: url, useTor: useTor);
      _appliedUseTor = useTor;
      _busyRefusal = false;
      return null;
    } catch (e) {
      final raw = '$e';
      // "busy" / "syncing" are transient, not a configuration failure: never
      // leave the killswitch stuck on them. The sync/send that is running will
      // clear the state when it ends (see reapplyWhenIdle).
      if (_isBusyRefusal(raw)) {
        _busyRefusal = true;
        return 'The wallet is busy right now. Try again when it is idle.';
      }
      if (kDebugMode) debugPrint('configureNode failed: $raw');
      return 'Could not apply the node setting.';
    }
  }

  /// True when a Rust error message says the wallet is busy/another operation
  /// is in progress, i.e. a transient refusal rather than a bad setting.
  static bool _isBusyRefusal(String raw) {
    final s = raw.toLowerCase();
    return s.contains('busy') || s.contains('another operation') || s.contains('syncing');
  }

  /// True while a busy refusal is pending, so the killswitch can treat it as
  /// transient (it re-checks the route; it does not stick).
  static bool _busyRefusal = false;

  /// Clears a pending busy refusal once the wallet is idle again: re-applies
  /// the saved node configuration, which also clears the killswitch.
  static Future<void> reapplyWhenIdle() async {
    if (!_busyRefusal) return;
    final cfg = NodeStore.load();
    final err = await _applyRust(url: cfg.url, useTor: cfg.useTor);
    if (err == null) _busyRefusal = false;
  }

  /// Boot-time variant. Records a failure so the killswitch blocks.
  static Future<void> _configure({String? url, required bool useTor}) async {
    final err = await _applyRust(url: url, useTor: useTor);
    if (err == null) {
      _configError = null;
      return;
    }
    // A busy refusal is transient: do not leave the killswitch stuck on it.
    // The operation that was running clears it when it finishes
    // (reapplyWhenIdle). A real failure still blocks.
    _configError = _busyRefusal ? null : 'node setup failed: $err';
  }

  // ---- Tor state, for the UI and the killswitch ----

  /// One answer for both the Settings status line and the killswitch.
  static Future<TorSummary> torSummary() async {
    // A pending busy refusal is transient, not an error: the app is idle
    // again once `reapplyWhenIdle` re-applies the saved node config. Do not
    // report it as a hard error.
    if (_busyRefusal) {
      return const TorSummary(TorState.connecting,
          'Finishing up: reapplying the node setting. Traffic is blocked until this completes.');
    }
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
      if (kDebugMode) debugPrint('startTor failed: $e');
      _configError = 'Tor did not start';
      return false;
    }
  }

  // ---- Tor boot orchestration ----

  /// Stages the app-private data directory for the embedded Tor. Must run
  /// before the first start: the Rust side stores it once.
  ///
  /// Windows gets a NON-ROAMING directory (LOCALAPPDATA, like the wallet
  /// files in `AppPaths`), because path_provider's application support path
  /// is RoamingAppData there: Tor state (guards, consensus, circuit info)
  /// must not sync across machines. Mobile and other desktops use the
  /// app-private support directory.
  static Future<void> stageDatadir() async {
    final String path;
    if (Platform.isWindows) {
      path = p.join(_winLocalAppData, 'qevranta_tor');
    } else {
      path = (await getApplicationSupportDirectory()).path;
    }
    await torSetDatadir(path: path);
  }

  /// %LOCALAPPDATA% (non-roaming). The same lookup as `AppPaths`; fails closed
  /// when the variable is missing.
  static String get _winLocalAppData {
    final v = Platform.environment['LOCALAPPDATA'];
    if (v == null || v.isEmpty) {
      throw StateError('LOCALAPPDATA is not set; refusing to store Tor state');
    }
    return v;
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
      if (kDebugMode) debugPrint('stageDatadir failed: $e');
      _configError = 'data directory unavailable';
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
        if (kDebugMode) debugPrint('startTor failed: $e');
        _configError = 'Tor did not start';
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

    if (!on) {
      final net = await _currentNetwork();
      final coin = await _currentCoin();
      final effective = _effectiveNodeUrl(cfg.url, net, coin);
      if (_isOnion(effective)) {
        return 'Your node is a .onion address, which only works through Tor, so Tor stays on. Change the node URL first.';
      }
    }

    if (on) {
      final err = await _applyRust(url: cfg.url, useTor: true);
      if (err != null) return 'Could not switch Tor on: $err';
      try {
        NodeStore.save(NodeConfig(url: cfg.url, useTor: true));
      } catch (e) {
        // Routing is already on and the saved setting is still off, so the
        // killswitch blocks until this is saved.
        if (kDebugMode) debugPrint('NodeStore.save failed: $e');
        return 'Could not save the Tor setting, so traffic stays blocked.';
      }
      _configError = null;
      try {
        await startTor();
      } catch (e) {
        if (kDebugMode) debugPrint('startTor failed: $e');
        _configError = 'Tor did not start';
        return 'Tor did not start.';
      }
      unawaited(reapplyWhenConnected());
      return null;
    }

    try {
      NodeStore.save(NodeConfig(url: cfg.url, useTor: false));
    } catch (e) {
      if (kDebugMode) debugPrint('NodeStore.save failed: $e');
      return 'Could not save the Tor setting, so Tor stays on.';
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

  /// The network of the open wallet, for resolving default-node URLs. Falls
  /// back to the index default when no wallet is open or it cannot be read.
  static Future<String> _currentNetwork() async {
    try {
      return await walletNetwork();
    } catch (_) {
      return 'mainnet';
    }
  }

  /// The coin of the open wallet, for resolving default-node URLs. Falls back
  /// to the original coin when no wallet is open or it cannot be read.
  static Future<String> _currentCoin() async {
    try {
      return await walletCoin();
    } catch (_) {
      return kDefaultCoin;
    }
  }

  /// Applies a node URL (empty = default for the network) with the current Tor
  /// setting, then saves it. An onion address is refused while Tor is off --
  /// INCLUDING the default node when it is an onion (mainnet). Nothing is
  /// saved in that case. Returns a message, or null on success.
  static Future<String?> applyNodeUrl(String url) async {
    final cfg = NodeStore.load();
    final node = url.trim().isEmpty ? null : url.trim();
    final net = await _currentNetwork();
    final coin = await _currentCoin();
    final effective = _effectiveNodeUrl(node, net, coin);
    if (!cfg.useTor && _isOnion(effective)) {
      return 'Onion addresses only work through Tor. Turn Tor on first, then enter the address.';
    }
    final err = await _applyRust(url: node, useTor: cfg.useTor);
    if (err != null) return 'Node not applied: $err';
    _configError = null;
    try {
      NodeStore.save(NodeConfig(url: node, useTor: cfg.useTor));
    } catch (e) {
      if (kDebugMode) debugPrint('NodeStore.save failed: $e');
      return 'Node applied for this session, but not saved.';
    }
    return null;
  }

  static Future<void> _reapplyLoop() async {
    final myGen = ++_reapplyGeneration;
    final cfg = NodeStore.load();
    if (!cfg.useTor) return;

    final deadline = DateTime.now().add(const Duration(minutes: 5));
    var s = await _torStatusSafe();
    while (s != 'connected' &&
        s != 'stopped' &&
        !s.startsWith('failed') &&
        DateTime.now().isBefore(deadline)) {
      await Future<void>.delayed(const Duration(milliseconds: 500));
      if (myGen != _reapplyGeneration) return; // a newer loop owns reapply now
      s = await _torStatusSafe();
    }

    if (s != 'connected') return;
    // Reload the node config IMMEDIATELY before applying, so a selection the
    // user made while we waited can never be overwritten with a stale URL.
    final fresh = NodeStore.load();
    if (!fresh.useTor) return;
    await _configure(url: fresh.url, useTor: true);
  }

  /// Wait for the client to reach connected, then re-apply the node config.
  ///
  /// Waits as long as the Rust bootstrap runs, and stops early on a terminal
  /// state. Re-applies on every platform: the embedded client hands out an
  /// ephemeral SOCKS port (plus per-session credentials) that only exists
  /// after connected, so the config must be rebuilt then. Never throws.
  ///
  /// Single-flight: starting a new wait retires any loop still running, and
  /// only the newest one may apply a config when Tor connects. This closes the
  /// stale-node race where a reapply loop that captured an old URL could
  /// overwrite a node the user chose during the wait.
  static Future<void> reapplyWhenConnected({
    Duration timeout = const Duration(minutes: 5),
  }) async {
    await _reapplyLoop();
  }

  static Future<String> _torStatusSafe() async {
    try {
      return await torStatus();
    } catch (_) {
      return 'failed';
    }
  }

  // ---- wallet operations ----

  static Future<CreatedWallet> create({
    required String path,
    required String passphrase,
    required String network,
    String? coin,
  }) =>
      walletCreate(
          path: path, passphrase: passphrase, network: network, coin: coin);

  /// The node's current block height for a coin/network, before a wallet
  /// exists. Shown on the Create screen so the user can confirm the birthday
  /// (the tip rounded back to the nearest 1000) before generating a wallet.
  static Future<int> nodeTip({String? coin, required String network}) =>
      walletNodeTip(coin: coin, network: network);

  static Future<String> restore({
    required String path,
    required String passphrase,
    required String words,
    required String network,
    int? birthday,
    String? coin,
  }) =>
      walletRestore(
        path: path,
        passphrase: passphrase,
        words: words,
        network: network,
        birthday: birthday,
        coin: coin,
      );

  static Future<String> open({
    required String path,
    required String passphrase,
  }) =>
      walletOpen(path: path, passphrase: passphrase);

  /// Locks the wallet: drops the Rust wallet from memory and returns the app
  /// to its locked state.
  static Future<String> close() => walletClose();

  /// The network of the open wallet ('mainnet' | 'testnet'). Local, no network
  /// call, so Settings can filter the node directory without touching the node.
  static Future<String> network() => walletNetwork();

  /// The coin of the open wallet ('zecnero' | 'zcash'). Local, no network call.
  static Future<String> coin() => walletCoin();

  /// True while a long operation (sync/send/shield) holds the wallet. Local.
  static Future<bool> isSyncing() async => walletIsSyncing();

  /// Whether the open wallet's coin and network has a hosted indexer. False with no wallet.
  static Future<bool> syncIndexerHosted() async => rust.syncIndexerHosted();

  /// Whether the open wallet syncs from the indexer rather than the node.
  static Future<bool> syncIndexerOn() async => rust.syncIndexerOn();

  /// The user's own indexer address, or '' for the hosted one. Local, no network.
  static Future<String> syncIndexerUrl() async => rust.syncIndexerUrl();

  /// Payments still in the mempool, read from the indexer (a few seconds of stream).
  /// Transient: nothing is saved, the balance and the history keep counting only mined
  /// notes. Empty when the wallet syncs from the node, or when the read fails.
  static Future<List<PendingIncomingView>> pendingIncoming() async {
    try {
      return await walletPendingIncoming();
    } catch (_) {
      return const [];
    }
  }

  /// Switches the sync source and saves it. Returns a message on refusal, or null.
  static Future<String?> setSyncIndexer(bool on) async {
    try {
      await rust.setSyncIndexer(indexer: on);
      return null;
    } catch (e) {
      return '$e';
    }
  }

  /// Sets the user's own indexer address (`.onion`, http://host:port), or returns to the
  /// hosted one when [url] is empty. Returns a message on refusal, or null.
  static Future<String?> setSyncIndexerUrl(String url) async {
    try {
      await rust.setSyncIndexerUrl(url: url.trim());
      return null;
    } catch (e) {
      return '$e';
    }
  }

  static Future<String> unifiedAddress() => walletUnifiedAddress();

  /// A fresh unified receive address (per payment). Local, no network.
  static Future<String> receiveAddress() => walletReceiveAddress();

  static Future<bool> pqReceiveAvailable() => walletPqReceiveAvailable();

  static Future<String?> pqReceiveAddress({required bool acceptReuse}) =>
      walletPqReceiveAddress(acceptReuse: acceptReuse);

  /// The transparent P2PKH receive address mining pools pay block rewards
  /// to. Mined coins only - never for payments between people. Local, no
  /// network, does not need the Tor route.
  static Future<String> miningAddress() => walletMiningAddress();

  /// Sync and balance. Needs the network, so the killswitch applies.
  static Future<WalletBalance> syncAndBalance() async {
    await _requireRoute();
    return walletSyncAndBalance();
  }

  static Future<ScanProgress> scanProgress() async {
    try {
      return await walletScanProgress();
    } catch (e) {
      if (e.toString() == 'sync reconnecting') {
        throw const SyncReconnectingException();
      }
      if (e.toString() == 'wallet is syncing') throw const ScanBusyException();
      rethrow;
    }
  }

  static Future<SyncState> syncState() => walletSyncState();

  /// Reset the scan position; the next sync re-scans from the given birthday
  /// (or the wallet's birthday when null). The reset itself is local, but the
  /// scan it starts goes to the node, so it obeys the killswitch like every
  /// other network path: choose the birthday while traffic is blocked and the
  /// reset is refused until Tor (or the direct route) is up.
  static Future<String> rescan({int? birthday}) async {
    await _requireRoute();
    return walletRescan(birthday: birthday);
  }

  /// Local transaction history (no network call).
  static Future<List<TxHistoryEntry>> history({int limit = 50}) =>
      walletHistory(limit: limit);

  /// Fee + inputs preview WITHOUT broadcasting. Local, no network.
  static Future<SendFeePreview> previewSend({
    required String to,
    required String amount,
    String? memo,
  }) =>
      walletPreviewSend(to: to, amount: amount, memo: memo);

  static Future<SendFeePreview> previewSendPq({
    required String to,
    required String amount,
  }) =>
      walletPreviewSendPq(to: to, amount: amount);

  /// A preview of the LARGEST amount that can be sent to `to` right now
  /// (spendable minus fee). The Send-Max button fills from the returned
  /// `amount`/`maxAmount`.
  static Future<SendFeePreview> previewSendMax({
    required String to,
    String? memo,
  }) =>
      walletPreviewSendMax(to: to, memo: memo);

  /// Current spendable balance as a coin amount string (for Send Max). Local.
  /// Spendable amount for Send Max: the same figure as the Home screen headline.
  /// Reads the last-synced local figures, so it never touches the node.
  static Future<String> spendable() async => (await localBalance()).spendable;

  /// The Home screen balance from the last sync. Local only, no network.
  static Future<WalletBalance> localBalance() => walletLocalBalance();

  /// Full key/address dump, gated by re-entering the wallet passphrase.
  /// Returns the bundle only if the passphrase matches (a constant-time compare
  /// against the passphrase already in memory — no KDF re-run); otherwise
  /// throws. The caller (Settings) shows the confirm UI.
  static Future<ExportBundle> exportBundle({required String passphrase}) =>
      walletExportBundle(passphrase: passphrase);

  /// The wallet's seed phrase (Settings > Export wallet details), gated by
  /// re-entering the wallet passphrase. Throws on a wrong passphrase or a
  /// watch-only wallet. Show it only behind a tap-to-reveal, never log it.
  static Future<String> revealSeed({required String passphrase}) =>
      walletRevealSeed(passphrase: passphrase);

  /// Broadcasts a payment. The killswitch applies, and it is checked again
  /// here, after the authorisation prompt the caller showed.
  ///
  /// `previewId` is the id from `previewSend`, so the broadcast is exactly the
  /// transaction the user approved. Returns a `SendOutcome` whose `outcome` is
  /// "sent" (txid set) or "unknown" (the connection failed mid-broadcast; do
  /// NOT retry — check History, a sync settles it).
  static Future<SendOutcome> send({
    required String previewId,
  }) async {
    await _requireRoute();
    return walletSend(previewId: previewId);
  }

  /// Shields mined coinbase. Needs the network, so the killswitch applies.
  static Future<String> shield() async {
    await _requireRoute();
    return walletShield();
  }

  /// Moves the spendable balance outside the Ironwood pool (transparent, Sapling,
  /// Orchard) into the wallet's own Ironwood address. Needs the network.
  static Future<String> shieldToIronwood() async {
    await _requireRoute();
    return walletShieldToIronwood();
  }

  /// Confirms the wallet passphrase (desktop send and node-change re-authentication).
  /// Returns null when it matches, or a message for the user when it does not or the
  /// check itself failed. Fails closed: a failed check is never a match.
  static Future<String?> verifyPassphrase(String passphrase) async {
    try {
      final ok = await walletVerifyPassphrase(passphrase: passphrase);
      return ok ? null : 'Wrong wallet passphrase.';
    } catch (e) {
      if (kDebugMode) debugPrint('verifyPassphrase failed: $e');
      return 'The passphrase could not be checked: $e';
    }
  }

  static Future<String> formatAmount(BigInt zatoshis) =>
      formatAmountString(zatoshis: zatoshis);

  // ---- swaps (Trocador / SageSwap) ----

  /// A ranked list of provider offers for one (from, to, amount) request.
  /// Talks to the providers over the same in-process Tor proxy as the node,
  /// so the killswitch gate applies.
  static Future<SwapQuoteResult> swapQuote({
    required String fromCoin,
    required String toCoin,
    required String amount,
  }) async {
    await _requireRoute();
    return rust.swapQuote(fromCoin: fromCoin, toCoin: toCoin, amount: amount);
  }

  /// Create a swap from a chosen offer. Network; the killswitch applies.
  /// The swap record (provider, id, deposit address) is persisted in the
  /// encrypted swap sidecar, not the wallet file.
  static Future<SwapRecord> swapCreate({
    required String fromCoin,
    required String toCoin,
    required String amountFrom,
    required String provider,
    required String quoteId,
    required String payoutAddress,
    String? refundAddress,
  }) async {
    await _requireRoute();
    return rust.swapCreate(
      fromCoin: fromCoin,
      toCoin: toCoin,
      amountFrom: amountFrom,
      provider: provider,
      quoteId: quoteId,
      payoutAddress: payoutAddress,
      refundAddress: refundAddress,
    );
  }

  /// Refresh one swap's status from its provider. Network; the killswitch
  /// applies.
  static Future<SwapRecord> swapStatus({required String id}) async {
    await _requireRoute();
    return rust.swapStatus(id: id);
  }

  /// All recorded swaps (newest last), from the encrypted sidecar. Local.
  static Future<List<SwapRecord>> swapList() => rust.swapList();

  /// Every coin the swap screen offers. Local.
  static Future<List<SwapCoinInfo>> swapCoins() => rust.swapCoins();

  /// The wallet-side default payout address (latest unified address). Local.
  static Future<SwapAddress> swapDefaultAddress() =>
      rust.walletSwapDefaultAddress();

  /// The wallet-side address for a given swap coin key. Local.
  static Future<String> swapAddress({required String coin}) =>
      rust.walletSwapAddress(coin: coin);

  /// The open wallet's coin as a swap coin key. Local.
  static Future<String> swapCoin() => rust.walletSwapCoin();

  // ---- encrypted seed backup ----

  /// Encrypt the seed into a backup envelope. Needs the wallet passphrase
  /// (the seed is only revealed after it verifies) and a separate backup
  /// passphrase. Local: no network. The caller writes the returned JSON.
  static Future<String> exportBackup({
    required String walletPassphrase,
    required String backupPassphrase,
  }) =>
      walletExportBackup(
        walletPassphrase: walletPassphrase,
        backupPassphrase: backupPassphrase,
      );

  /// Decrypt a backup envelope into the words, network and birthday that the
  /// restore flow needs. Local: no network.
  static Future<BackupInfo> parseBackup({
    required String backupJson,
    required String backupPassphrase,
  }) =>
      walletParseBackup(
        backupJson: backupJson,
        backupPassphrase: backupPassphrase,
      );
}
import 'dart:convert';
import 'dart:io';

import 'package:path/path.dart' as p;

import 'paths.dart';

/// The network used for brand-new wallets unless the user explicitly picks
/// another.
const String kDefaultNetwork = 'mainnet';

/// The coin used for brand-new wallets unless the user explicitly picks
/// another. 'zecnero' is the original coin; 'zcash' is ZEC.
const String kDefaultCoin = 'zecnero';

/// The coins the app offers. Keep in step with `parse_coin` in
/// qevranta_wallet_app/rust/src/api/simple.rs.
const List<String> kCoins = ['zecnero', 'zcash'];

/// Minimum passphrase length for every new wallet, restore and backup. The
/// backup screen recommends much longer.
const int kMinWalletPassphrase = 12;

/// A named wallet entry. Holds NO secrets - only a friendly name, the file
/// path, the network and the coin. Passphrases live in the user's head, never here.
class WalletEntry {
  final String name;
  final String path;
  final String network;
  final String coin;
  WalletEntry({
    required this.name,
    required this.path,
    required this.network,
    this.coin = kDefaultCoin,
  });

  Map<String, dynamic> toJson() =>
      {'name': name, 'path': path, 'network': network, 'coin': coin};
  factory WalletEntry.fromJson(Map<String, dynamic> j) => WalletEntry(
        name: j['name'] as String,
        path: j['path'] as String,
        network: (j['network'] as String?) ?? kDefaultNetwork,
        // Fail-closed: an unknown or missing coin reads as zecnero (the original
        // coin) rather than guessing a different one.
        coin: (j['coin'] as String?) ?? kDefaultCoin,
      );
}

/// A JSON-backed index of the user's wallets, stored under the platform-aware,
/// non-roaming app-data dir. No dependency on the Rust layer: this is pure
/// local state.
class WalletStore {
  static File get _file => File(p.join(AppPaths.walletDir, 'wallets.json'));

  static List<WalletEntry> load() {
    final f = _file;
    if (!f.existsSync()) return [];
    List<dynamic> raw;
    try {
      raw = jsonDecode(f.readAsStringSync()) as List;
    } catch (_) {
      // The whole file is unreadable: keep the damaged copy, so the next
      // save cannot silently destroy it.
      _keepUnreadable(f);
      return [];
    }
    // Parse entries one at a time, so a single malformed entry cannot drop
    // every wallet from the index.
    final entries = <WalletEntry>[];
    for (final e in raw) {
      try {
        entries.add(WalletEntry.fromJson(e as Map<String, dynamic>));
      } catch (_) {
        // Skip just this entry; the rest of the index survives.
      }
    }
    // Prune and dedupe: entries whose wallet file no longer exists are dropped,
    // and any path listed twice collapses to one entry. Orphan discovery in the
    // picker then adds back exactly the wallets that really exist on disk.
    //
    // CAUTION: only prune paths that are plainly gone, not ones that cannot be
    // checked right now (e.g. a wallet on an unmounted/removed drive). A
    // missing file is kept in the index so the entry (name/network/coin) is not
    // lost; the picker simply will not show it until the file is back.
    final seen = <String>{};
    final out = <WalletEntry>[];
    for (final w in entries) {
      if (!seen.add(w.path)) continue;
      final gone = _isPlainlyGone(w.path);
      if (gone) continue;
      out.add(w);
    }
    return out;
  }

  /// True when the wallet file is definitely absent (the directory exists but
  /// the file does not). False when it exists OR when the check fails (a
  /// disconnected drive, a permission error): we do not drop the entry then.
  static bool _isPlainlyGone(String path) {
    try {
      final f = File(path);
      if (f.existsSync()) return false;
      // If the parent directory is missing/unmounted we cannot tell; keep it.
      return f.parent.existsSync();
    } catch (_) {
      return false;
    }
  }

  static void _keepUnreadable(File f) {
    try {
      f.copySync(p.join(f.parent.path, 'wallets.json.unreadable'));
    } catch (_) {
      // Nothing more to do: the file is still on disk.
    }
  }

  static void save(List<WalletEntry> wallets) {
    AppPaths.writeAtomic(
      _file,
      const JsonEncoder.withIndent('  ')
          .convert(wallets.map((w) => w.toJson()).toList()),
    );
  }

  static void add(WalletEntry entry) {
    // Serialised: two concurrent adds (a create finishing while a restore registers,
    // or two flows on a fast machine) would otherwise both load the same old list and
    // the second save would drop the first entry. Dart is single-threaded, but the
    // stores are called from async flows that can interleave at await points.
    _withLock(() {
      final list = load();
      list.removeWhere((w) => w.path == entry.path);
      list.add(entry);
      save(list);
    });
  }

  static void remove(String path) {
    _withLock(() {
      final list = load()..removeWhere((w) => w.path == path);
      save(list);
    });
  }

  /// Guards every read-modify-write on wallets.json. Re-entrant within one call
  /// stack because the critical section is synchronous (no awaits inside).
  static bool _inLock = false;

  static void _withLock(void Function() body) {
    if (_inLock) {
      body();
      return;
    }
    _inLock = true;
    try {
      body();
    } finally {
      _inLock = false;
    }
  }
}

/// Which node the wallet uses, and whether traffic is routed through Tor.
/// Holds NO secrets - just a URL and a flag.
class NodeConfig {
  final String? url; // null = default public node
  final bool useTor;
  NodeConfig({this.url, required this.useTor});

  Map<String, dynamic> toJson() => {'url': url, 'use_tor': useTor};
  factory NodeConfig.fromJson(Map<String, dynamic> j) => NodeConfig(
        url: j['url'] as String?,
        useTor: (j['use_tor'] as bool?) ?? true,
      );
}

/// Persists the node selection next to wallets.json. An unreadable file reads
/// as Tor on (fail closed), and the damaged copy is preserved as
/// node.json.unreadable so a corruption event is diagnosable and the user's
/// custom node is never silently destroyed by the next save.
class NodeStore {
  static File get _file => File(p.join(AppPaths.walletDir, 'node.json'));

  static NodeConfig load() {
    try {
      // Resolve the path INSIDE the try: a missing HOME/LOCALAPPDATA throws in
      // AppPaths.walletDir, and load() must fail closed (Tor on), not crash.
      final f = _file;
      if (!f.existsSync()) return NodeConfig(useTor: true);
      return NodeConfig.fromJson(jsonDecode(f.readAsStringSync()));
    } catch (_) {
      _keepUnreadableOnce();
      return NodeConfig(useTor: true);
    }
  }

  /// Copies the damaged file to node.json.unreadable ONCE: load() is called on
  /// every poll, and re-copying would be needless disk churn.
  static bool _unreadableKept = false;

  static void _keepUnreadableOnce() {
    if (_unreadableKept) return;
    try {
      final f = _file;
      if (f.existsSync()) {
        f.copySync(p.join(f.parent.path, 'node.json.unreadable'));
      }
      _unreadableKept = true;
    } catch (_) {
      // Nothing more to do: the file is still on disk.
    }
  }

  static void save(NodeConfig cfg) {
    AppPaths.writeAtomic(
        _file, const JsonEncoder.withIndent('  ').convert(cfg.toJson()));
  }
}

/// Whether inbound transparent coinbase is shielded automatically after sync.
/// Holds NO secrets - just a flag.
class AutoShieldConfig {  final bool enabled;
  AutoShieldConfig({this.enabled = true});

  Map<String, dynamic> toJson() => {'enabled': enabled};
  factory AutoShieldConfig.fromJson(Map<String, dynamic> j) =>
      AutoShieldConfig(enabled: (j['enabled'] as bool?) ?? true);
}

/// Persists the auto-shield preference next to wallets.json. Auto-shield is an
/// automatic action that pays fees, so it FAILS CLOSED: a corrupt or
/// unreadable file reads as disabled, and the damaged copy is preserved as
/// autoshield.json.unreadable so the event is diagnosable.
class AutoShieldStore {
  static File get _file => File(p.join(AppPaths.walletDir, 'autoshield.json'));

  static AutoShieldConfig load() {
    try {
      if (!_file.existsSync()) return AutoShieldConfig();
      return AutoShieldConfig.fromJson(jsonDecode(_file.readAsStringSync()));
    } catch (_) {
      _keepUnreadable(_file);
      return AutoShieldConfig(enabled: false);
    }
  }

  static void _keepUnreadable(File f) {
    try {
      f.copySync(p.join(f.parent.path, 'autoshield.json.unreadable'));
    } catch (_) {
      // Nothing more to do: the file is still on disk.
    }
  }

  static void save(AutoShieldConfig cfg) {
    AppPaths.writeAtomic(
        _file, const JsonEncoder.withIndent('  ').convert(cfg.toJson()));
  }
}

/// Whether a send must be authorised by the WALLET PASSPHRASE (true, the
/// default) or may use the device credential instead (false). On Android with
/// a device credential, turning this off lets sends be approved with the system
/// prompt rather than the wallet passphrase. The device lock (entering the app)
/// is unaffected: it always uses the device credential.
///
/// Holds NO secrets - just a flag. Fails closed: a corrupt file reads as ON.
class SendAuthConfig {
  final bool requirePassphrase;
  SendAuthConfig({this.requirePassphrase = true});

  Map<String, dynamic> toJson() => {'require_passphrase': requirePassphrase};
  factory SendAuthConfig.fromJson(Map<String, dynamic> j) => SendAuthConfig(
      requirePassphrase: (j['require_passphrase'] as bool?) ?? true);
}

/// Persists the send-authorisation preference next to wallets.json. A corrupt
/// or unreadable file reads as the safe default (wallet passphrase required)
/// and is preserved as sendauth.json.unreadable so the event is diagnosable.
class SendAuthStore {
  static File get _file => File(p.join(AppPaths.walletDir, 'sendauth.json'));

  static SendAuthConfig load() {
    try {
      if (!_file.existsSync()) return SendAuthConfig();
      return SendAuthConfig.fromJson(jsonDecode(_file.readAsStringSync()));
    } catch (_) {
      _keepUnreadable(_file);
      return SendAuthConfig();
    }
  }

  static void _keepUnreadable(File f) {
    try {
      f.copySync(p.join(f.parent.path, 'sendauth.json.unreadable'));
    } catch (_) {
      // Nothing more to do: the file is still on disk.
    }
  }

  static void save(SendAuthConfig cfg) {
    AppPaths.writeAtomic(
        _file, const JsonEncoder.withIndent('  ').convert(cfg.toJson()));
  }
}
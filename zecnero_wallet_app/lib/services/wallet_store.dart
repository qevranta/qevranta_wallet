import 'dart:convert';
import 'dart:io';

import 'package:path/path.dart' as p;

import 'paths.dart';

/// The network used for brand-new wallets unless the user explicitly picks
/// another.
const String kDefaultNetwork = 'mainnet';

/// Minimum passphrase length for every new wallet, restore and backup. The
/// backup screen recommends much longer.
const int kMinWalletPassphrase = 12;

/// A named wallet entry. Holds NO secrets - only a friendly name, the file
/// path, and the network. Passphrases live in the user's head, never here.
class WalletEntry {
  final String name;
  final String path;
  final String network;
  WalletEntry({required this.name, required this.path, required this.network});

  Map<String, dynamic> toJson() => {'name': name, 'path': path, 'network': network};
  factory WalletEntry.fromJson(Map<String, dynamic> j) => WalletEntry(
        name: j['name'] as String,
        path: j['path'] as String,
        network: (j['network'] as String?) ?? kDefaultNetwork,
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
    try {
      final list = (jsonDecode(f.readAsStringSync()) as List)
          .map((e) => WalletEntry.fromJson(e as Map<String, dynamic>))
          .toList();
      // Prune and dedupe: entries whose wallet file no longer exists are dropped,
      // and any path listed twice collapses to one entry. Orphan discovery in the
      // picker then adds back exactly the wallets that really exist on disk.
      final seen = <String>{};
      final out = <WalletEntry>[];
      for (final w in list) {
        if (!seen.add(w.path)) continue;
        if (!File(w.path).existsSync()) continue;
        out.add(w);
      }
      return out;
    } catch (_) {
      // Keep the unreadable copy, so the next save cannot silently destroy it.
      _keepUnreadable(f);
      return [];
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
    final list = load();
    list.removeWhere((w) => w.path == entry.path);
    list.add(entry);
    save(list);
  }

  static void remove(String path) {
    final list = load()..removeWhere((w) => w.path == path);
    save(list);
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
      if (!_file.existsSync()) return NodeConfig(useTor: true);
      return NodeConfig.fromJson(jsonDecode(_file.readAsStringSync()));
    } catch (_) {
      _keepUnreadable(_file);
      return NodeConfig(useTor: true);
    }
  }

  static void _keepUnreadable(File f) {
    try {
      f.copySync(p.join(f.parent.path, 'node.json.unreadable'));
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
class AutoShieldConfig {
  final bool enabled;
  AutoShieldConfig({this.enabled = true});

  Map<String, dynamic> toJson() => {'enabled': enabled};
  factory AutoShieldConfig.fromJson(Map<String, dynamic> j) =>
      AutoShieldConfig(enabled: (j['enabled'] as bool?) ?? true);
}

/// Persists the auto-shield preference next to wallets.json.
class AutoShieldStore {
  static File get _file => File(p.join(AppPaths.walletDir, 'autoshield.json'));

  static AutoShieldConfig load() {
    try {
      if (!_file.existsSync()) return AutoShieldConfig();
      return AutoShieldConfig.fromJson(jsonDecode(_file.readAsStringSync()));
    } catch (_) {
      return AutoShieldConfig();
    }
  }

  static void save(AutoShieldConfig cfg) {
    AppPaths.writeAtomic(
        _file, const JsonEncoder.withIndent('  ').convert(cfg.toJson()));
  }
}
import 'dart:convert';
import 'dart:io';

import 'package:path/path.dart' as p;

import 'paths.dart';
import 'wallet_store.dart' show NodeStore;

/// A node the user can pick in Settings. Presets ship with the app; custom
/// nodes are the user's own and persist in nodes.json.
class NodeEntry {
  final String name;
  final String url; // full URL, including scheme (and port)
  final String network; // 'mainnet' | 'testnet'
  final bool isPreset;

  const NodeEntry({
    required this.name,
    required this.url,
    required this.network,
    this.isPreset = false,
  });

  Map<String, dynamic> toJson() =>
      {'name': name, 'url': url, 'network': network};

  factory NodeEntry.fromJson(Map<String, dynamic> j) => NodeEntry(
        name: j['name'] as String,
        url: j['url'] as String,
        network: j['network'] as String,
      );

  /// A short label for the directory row: host only, no scheme/port noise.
  String get hostLabel {
    final noScheme = url.replaceFirst(RegExp(r'^https?://'), '');
    return noScheme.split('/').first;
  }
}

/// Nodes that ship with the wallet. The Qevranta mainnet onion is the default
/// node for mainnet wallets (mirrors MAINNET_DEFAULT_NODE in simple.rs); the
/// official public node serves testnet only (zecnero-wallet rpc.rs).
const List<NodeEntry> kNodePresets = [
  NodeEntry(
    name: 'Qevranta (default)',
    url: 'http://cjyw4wz3azc7iuif4z6xnatcnxz2ukgj7patjqhxfx2g3rwchabumgad.onion:9091',
    network: 'mainnet',
    isPreset: true,
  ),
  NodeEntry(
    name: 'Zecnero public node (testnet)',
    url: 'https://node.zecnero.org',
    network: 'testnet',
    isPreset: true,
  ),
];

/// Persists the user's custom nodes next to wallets.json. Holds NO secrets -
/// names and URLs only. An unreadable file reads as empty, and presets always
/// work regardless.
class CustomNodeStore {
  static File get _file => File(p.join(AppPaths.walletDir, 'nodes.json'));

  static List<NodeEntry> load() {
    try {
      if (!_file.existsSync()) return [];
      final list = jsonDecode(_file.readAsStringSync()) as List;
      return list
          .map((e) => NodeEntry.fromJson(e as Map<String, dynamic>))
          .where((n) => n.name.isNotEmpty && n.url.isNotEmpty)
          .toList();
    } catch (_) {
      return [];
    }
  }

  static void save(List<NodeEntry> nodes) {
    AppPaths.writeAtomic(
        _file, const JsonEncoder.withIndent('  ').convert(nodes));
  }

  static void add(NodeEntry node) {
    final list = load();
    // Same URL + network replaces the old entry, so the user cannot pile up
    // duplicates of one node under different names.
    list.removeWhere(
        (n) => n.url == node.url && n.network == node.network);
    list.add(node);
    save(list);
  }

  static void remove(NodeEntry node) {
    final list = load()
      ..removeWhere((n) => n.url == node.url && n.network == node.network);
    save(list);
  }
}

/// The whole node directory the Settings screen shows: presets first, then
/// the user's custom nodes, filtered by network.
List<NodeEntry> nodeDirectory(String network) {
  final customs = CustomNodeStore.load().where((n) => n.network == network);
  return [...kNodePresets.where((n) => n.network == network), ...customs];
}

/// Validates a node URL the same way the Rust layer does (scheme only; the
/// deeper check happens in set_node). Returns an error message, or null.
String? validateNodeUrl(String url) {
  final text = url.trim();
  if (text.isEmpty) return null; // empty = default
  if (!text.startsWith('http://') && !text.startsWith('https://')) {
    return 'The node URL must start with http:// or https://';
  }
  return null;
}

extension NodeDirectoryExt on NodeStore {
  /// The directory entry that matches the currently saved selection, or null
  /// when the selection is "default" or a URL that is not in the directory.
  NodeEntry? selectedEntry(String network) {
    final cfg = NodeStore.load();
    final url = cfg.url;
    if (url == null) return null;
    try {
      return nodeDirectory(network).firstWhere((n) => n.url == url);
    } catch (_) {
      return null;
    }
  }
}

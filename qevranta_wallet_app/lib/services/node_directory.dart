import 'dart:convert';
import 'dart:io';

import 'package:path/path.dart' as p;

import 'paths.dart';
import 'wallet_store.dart';

/// A node the user can pick in Settings. Presets ship with the app; custom
/// nodes are the user's own and persist in nodes.json.
class NodeEntry {
  final String name;
  final String url; // full URL, including scheme (and port)
  final String network; // 'mainnet' | 'testnet'
  final String coin; // 'zecnero' | 'zcash'
  final bool isPreset;

  const NodeEntry({
    required this.name,
    required this.url,
    required this.network,
    this.coin = kDefaultCoin,
    this.isPreset = false,
  });

  Map<String, dynamic> toJson() =>
      {'name': name, 'url': url, 'network': network, 'coin': coin};

  factory NodeEntry.fromJson(Map<String, dynamic> j) => NodeEntry(
        name: j['name'] as String,
        url: j['url'] as String,
        network: j['network'] as String,
        // Fail-closed: a node.json entry saved before the coin field existed
        // belongs to the original coin.
        coin: (j['coin'] as String?) ?? kDefaultCoin,
      );

  /// A short label for the directory row: host only, no scheme/port noise.
  String get hostLabel {
    final noScheme = url.replaceFirst(RegExp(r'^https?://'), '');
    return noScheme.split('/').first;
  }
}

/// Nodes that ship with the wallet. Every (coin, network) pair that has a
/// Qevranta onion uses it as its default node (mirrors the *_DEFAULT_NODE
/// constants in simple.rs): ZMR mainnet (:9091), ZMR testnet (:9090) and ZEC
/// mainnet (Zebra, 127.0.0.1:8232, Tor forwarded on the same port). ZEC testnet
/// has no Qevranta onion yet and keeps the upstream public testnet node.
const List<NodeEntry> kNodePresets = [
  NodeEntry(
    name: 'Qevranta (default)',
    url: 'http://cjyw4wz3azc7iuif4z6xnatcnxz2ukgj7patjqhxfx2g3rwchabumgad.onion:9091',
    network: 'mainnet',
    coin: 'zecnero',
    isPreset: true,
  ),
  NodeEntry(
    name: 'Qevranta (testnet)',
    url: 'http://j3eh5yi4peikp52sidgmpd5ci625mhbeucd5gedyrb6wkysmlvhy6cqd.onion:9090',
    network: 'testnet',
    coin: 'zecnero',
    isPreset: true,
  ),
  NodeEntry(
    name: 'Qevranta Zcash (default)',
    url: 'http://fb4e45bs2eawywcxj34cgoq5tpoeemfrhjxo74wymurfjdv3ypimbtid.onion:8232',
    network: 'mainnet',
    coin: 'zcash',
    isPreset: true,
  ),
];

/// Persists the user's custom nodes next to wallets.json. Holds NO secrets -
/// names and URLs only. The rule is: never overwrite a file you could not
/// read. An unreadable or malformed file is preserved as nodes.json.unreadable
/// and reads as empty, and writes are refused until it is repaired or removed,
/// so one corruption event can never silently delete the user's custom node
/// list. Presets always work regardless.
class CustomNodeStore {
  static File get _file => File(p.join(AppPaths.walletDir, 'nodes.json'));

  /// Non-null after a read failure: a damaged file was found and preserved.
  /// While set, add/remove are refused rather than overwrite it.
  static bool _unreadable = false;

  static List<NodeEntry> load() {
    _unreadable = false;
    try {
      if (!_file.existsSync()) return [];
      final raw = jsonDecode(_file.readAsStringSync()) as List;
      // Parse entries one at a time, so a single malformed entry cannot drop
      // every custom node from the list.
      final out = <NodeEntry>[];
      for (final e in raw) {
        try {
          final n = NodeEntry.fromJson(e as Map<String, dynamic>);
          if (n.name.isNotEmpty && n.url.isNotEmpty) out.add(n);
        } catch (_) {
          // Skip just this entry; the rest survive.
        }
      }
      return out;
    } catch (_) {
      _unreadable = true;
      _keepUnreadable();
      return [];
    }
  }

  static void _keepUnreadable() {
    try {
      _file.copySync(p.join(_file.parent.path, 'nodes.json.unreadable'));
    } catch (_) {
      // Nothing more to do: the file is still on disk.
    }
  }

  /// Throws when the file on disk is unreadable, so callers never overwrite
  /// data they could not read. The UI surfaces the message.
  static void save(List<NodeEntry> nodes) {
    if (_unreadable) {
      throw StateError('nodes.json is unreadable (a copy was saved as '
          'nodes.json.unreadable). Fix or delete that file first, then retry.');
    }
    AppPaths.writeAtomic(
        _file, const JsonEncoder.withIndent('  ').convert(nodes));
  }

  static void add(NodeEntry node) {
    final list = load();
    // Same URL + network + coin replaces the old entry, so the user cannot
    // pile up duplicates of one node under different names.
    list.removeWhere((n) =>
        n.url == node.url && n.network == node.network && n.coin == node.coin);
    list.add(node);
    save(list);
  }

  static void remove(NodeEntry node) {
    final list = load()
      ..removeWhere((n) =>
          n.url == node.url && n.network == node.network && n.coin == node.coin);
    save(list);
  }
}

/// The whole node directory the Settings screen shows: presets first, then
/// the user's custom nodes, filtered by network and coin.
///
/// Deduplicated by URL: a custom node with the same URL as a preset (or with
/// the same URL as another custom node) must not appear twice, and must not
/// appear twice as selected. The preset wins, so a duplicate custom entry is
/// dropped from the view (the saved entry is untouched).
List<NodeEntry> nodeDirectory(String network, {String coin = kDefaultCoin}) {
  final seen = <String>{};
  final out = <NodeEntry>[];
  for (final n in kNodePresets.where((n) => n.network == network && n.coin == coin)) {
    if (seen.add(n.url)) out.add(n);
  }
  for (final n in CustomNodeStore.load()
      .where((n) => n.network == network && n.coin == coin)) {
    if (seen.add(n.url)) out.add(n);
  }
  return out;
}

/// True when [url]'s HOST is an .onion name. Such a node works only through
/// Tor. Tests the parsed host's suffix, never a substring of the whole URL --
/// '?x=.onion' query strings must not fool it. A null/blank URL is NOT onion
/// (it means "default node", which may be onion: resolve it first).
bool isOnionHost(String? url) {
  final text = url?.trim() ?? '';
  if (text.isEmpty) return false;
  return Uri.tryParse(text)?.host.toLowerCase().endsWith('.onion') ?? false;
}

/// The default node URL for [network] and [coin]: what Rust resolves when the
/// saved selection is "default" (empty URL). Mirrors MAINNET_DEFAULT_NODE /
/// ZEC_MAINNET_DEFAULT_NODE in simple.rs and RpcConfig::public() for testnet.
/// Used for the onion check on "use default", so the same refusal covers the
/// default as an explicit node. Keep in sync with kNodePresets.
String? defaultNodeUrl(String network, {String coin = kDefaultCoin}) {
  for (final n in kNodePresets) {
    if (n.network == network && n.coin == coin && n.isPreset) return n.url;
  }
  return null;
}

/// Validates a node URL before it is applied anywhere. Parses the URL, so an
/// empty host ('http://'), user info, or whitespace is rejected instead of
/// slipping through a scheme-prefix check. Empty input means "use default"
/// and is valid. Returns an error message, or null.
String? validateNodeUrl(String url) {
  final text = url.trim();
  if (text.isEmpty) return null; // empty = default
  final uri = Uri.tryParse(text);
  if (uri == null ||
      (uri.scheme != 'http' && uri.scheme != 'https') ||
      uri.host.isEmpty ||
      uri.userInfo.isNotEmpty ||
      RegExp(r'\s').hasMatch(text)) {
    return 'Enter a full address such as http://host:port';
  }
  return null;
}

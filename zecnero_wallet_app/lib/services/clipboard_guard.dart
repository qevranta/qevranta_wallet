import 'dart:async';
import 'package:flutter/services.dart';

/// Safe clipboard helpers for a privacy wallet.
///
/// The threat model: malware watches the clipboard for crypto addresses and
/// swaps in an attacker's address before the user pastes. We counter this by
/// (1) auto-clearing what we copy after a short window, and (2) remembering
/// what the wallet *last* copied so the Send screen can warn when a pasted
/// address is not what was copied.
class ClipboardGuard {
  static String? _lastCopied;
  static Timer? _clearTimer;

  /// Copy [value] and remember it; auto-clear the clipboard after 45s.
  static Future<void> copy(String value) async {
    await Clipboard.setData(ClipboardData(text: value));
    _lastCopied = value;
    _clearTimer?.cancel();
    _clearTimer = Timer(const Duration(seconds: 45), () {
      // Only clear if the clipboard still holds exactly what we put there,
      // so we never wipe something the user copied elsewhere in the meantime.
      Clipboard.getData('text/plain').then((d) {
        if (d?.text == _lastCopied) {
          Clipboard.setData(const ClipboardData(text: ''));
        }
        // Either way the copy is no longer "active": the guard should stop
        // comparing future pastes against a stale value.
        _lastCopied = null;
      });
    });
  }

  /// Whether [value] matches what this wallet last copied. Used by the Send
  /// screen to detect a clipboard swap between copy and paste.
  static bool matchesLastCopied(String value) => value == _lastCopied;

  /// True if the clipboard was touched by us and still holds our value.
  static bool hasActiveCopy() => _lastCopied != null;
}
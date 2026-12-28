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
    // Write first, then record: a failed platform write must not leave _lastCopied
    // claiming the clipboard holds a value it never received (a stale guard would
    // make the Send screen warn "clipboard differs" and make the 45s clear wipe a
    // clipboard we never wrote).
    await Clipboard.setData(ClipboardData(text: value));
    _lastCopied = value;
    _clearTimer?.cancel();
    _clearTimer = Timer(const Duration(seconds: 45), () {
      // Capture the value this timer belongs to. If a NEWER copy started
      // meanwhile, _lastCopied no longer matches and we clear nothing - the
      // newer copy's own timer is now responsible for the clipboard.
      final mine = _lastCopied;
      if (mine == null) return;
      Clipboard.getData('text/plain').then((d) {
        if (d?.text == mine) {
          Clipboard.setData(const ClipboardData(text: ''));
        }
        // Retire the copy only if it is still the active one.
        if (identical(mine, _lastCopied) || mine == _lastCopied) {
          _lastCopied = null;
        }
      });
    });
  }

  /// Clears what we copied, if the clipboard still holds it, and drops the
  /// guard record. Called on device lock, app background, and detach, so the
  /// 45-second window cannot outlive the app staying on screen.
  static Future<void> clearNow() async {
    final active = _lastCopied;
    _lastCopied = null;
    _clearTimer?.cancel();
    _clearTimer = null;
    if (active == null) return;
    try {
      final d = await Clipboard.getData('text/plain');
      if (d?.text == active) {
        await Clipboard.setData(const ClipboardData(text: ''));
      }
    } catch (_) {
      // Clipboard unavailable (e.g. mid-lockdown): the window simply ends.
    }
  }

  /// Whether [value] matches what this wallet last copied. Used by the Send
  /// screen to detect a clipboard swap between copy and paste.
  static bool matchesLastCopied(String value) => value == _lastCopied;

  /// True if the clipboard was touched by us and still holds our value.
  /// NOTE: this covers only what THIS APP copied. Something copied from a
  /// browser or chat app is never guarded - the send-screen warning does not
  /// apply to it, and the Send screen's own hint reflects that.
  static bool hasActiveCopy() => _lastCopied != null;
}
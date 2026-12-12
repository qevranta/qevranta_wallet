import 'dart:async';

import 'package:flutter/services.dart';

/// Native security calls on the `net.qevranta.wallet/security` channel
/// (MainActivity.kt). Desktop has no such channel.

/// Device-credential checks: the system prompt (PIN, pattern, password, or
/// fingerprint, whichever the device uses).
class DeviceAuth {
  DeviceAuth._();

  static const _channel = MethodChannel('net.qevranta.wallet/security');

  /// True or false when known. Null when the check could not be made (no
  /// channel, or a native error). Callers must treat null as UNKNOWN, never as
  /// "no credential".
  static Future<bool?> isDeviceSecure() async {
    try {
      return await _channel.invokeMethod<bool>('isDeviceSecure');
    } on MissingPluginException {
      return null;
    } on PlatformException {
      return null;
    }
  }

  /// Show the credential prompt. True only when confirmed. False when declined,
  /// cancelled, unavailable, or timed out. Fails closed.
  static Future<bool> confirm({
    required String title,
    required String body,
  }) async {
    try {
      final ok = await _channel
          .invokeMethod<bool>('confirmDeviceCredential', {
            'title': title,
            'body': body,
          })
          .timeout(const Duration(minutes: 2), onTimeout: () => false);
      return ok ?? false;
    } on MissingPluginException {
      return false;
    } on PlatformException {
      return false;
    }
  }
}

/// Screenshot and recents-thumbnail protection (FLAG_SECURE). Reference-counted:
/// a screen that needs protection calls [enable] on entry and [disable] on exit.
/// The flag clears only when the last holder leaves.
class ScreenSecurity {
  ScreenSecurity._();

  static const _channel = MethodChannel('net.qevranta.wallet/security');
  static int _holders = 0;

  static void enable() {
    _holders++;
    if (_holders == 1) unawaited(_set(true));
  }

  static void disable() {
    if (_holders == 0) return;
    _holders--;
    if (_holders == 0) unawaited(_set(false));
  }

  /// Run [action] with protection lifted, then restore it. Used for screens the
  /// user must be able to photograph or share, such as the receive QR code.
  static Future<T> exempt<T>(Future<T> Function() action) async {
    disable();
    try {
      return await action();
    } finally {
      enable();
    }
  }

  static Future<void> _set(bool on) async {
    try {
      await _channel.invokeMethod<void>('setSecure', {'on': on});
    } on MissingPluginException {
      // Desktop: nothing to set.
    }
  }
}

/// Marks native system UI that pauses this app: the credential prompt and the
/// document picker. While one is active, the lifecycle handlers leave Tor and
/// the app lock alone.
class SystemUi {
  SystemUi._();

  static int _depth = 0;

  static bool get active => _depth > 0;

  static Future<T> run<T>(Future<T> Function() action) async {
    _depth++;
    try {
      return await action();
    } finally {
      _depth--;
    }
  }
}
import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

/// Native security calls on the `net.qevranta.wallet/security` channel
/// (MainActivity.kt). Desktop has no such channel.

/// The outcome of a device-credential prompt, so callers can tell a user
/// cancel from "no credential / unavailable" from a native error.
enum DeviceAuthResult {
  /// The credential was confirmed.
  ok,

  /// The user dismissed or cancelled the prompt.
  cancelled,

  /// The device has no usable credential (or the system could not show one).
  unavailable,

  /// The prompt timed out without an answer.
  timedOut,

  /// A native error (channel failure, unexpected exception).
  error,
}

/// The native channel both security classes below share.
const _securityChannel = MethodChannel('net.qevranta.wallet/security');

/// Device-credential checks: the system prompt (PIN, pattern, password, or
/// fingerprint, whichever the device uses).
class DeviceAuth {
  DeviceAuth._();

  static const _channel = _securityChannel;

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
    } catch (_) {
      // Unknown native state: never map it to "no credential".
      return null;
    }
  }

  /// Show the credential prompt and return the outcome. Fails closed: any
  /// unexpected result reads as [DeviceAuthResult.error], never as success.
  ///
  /// The native side reports one of `ok`, `cancelled`, `unavailable`, `error`
  /// (a String); a bad/unknown value maps to [DeviceAuthResult.error].
  static Future<DeviceAuthResult> confirmDetailed({
    required String title,
    required String body,
  }) async {
    try {
      final r = await _channel
          .invokeMethod<String>('confirmDeviceCredential', {
            'title': title,
            'body': body,
          })
          .timeout(const Duration(minutes: 2), onTimeout: () => 'timed_out');
      switch (r) {
        case 'ok':
          return DeviceAuthResult.ok;
        case 'cancelled':
          return DeviceAuthResult.cancelled;
        case 'unavailable':
          return DeviceAuthResult.unavailable;
        case 'timed_out':
          return DeviceAuthResult.timedOut;
        default:
          return DeviceAuthResult.error;
      }
    } on MissingPluginException {
      return DeviceAuthResult.unavailable;
    } on PlatformException {
      return DeviceAuthResult.error;
    } catch (_) {
      return DeviceAuthResult.error;
    }
  }

  /// Show the credential prompt. True only when confirmed.
  static Future<bool> confirm({
    required String title,
    required String body,
  }) async =>
      await confirmDetailed(title: title, body: body) == DeviceAuthResult.ok;
}

/// Screenshot and recents-thumbnail protection (FLAG_SECURE). Reference-counted:
/// a screen that needs protection calls [enable] on entry and [disable] on exit.
/// The flag clears only when the last holder leaves.
class ScreenSecurity {
  ScreenSecurity._();

  static const _channel = _securityChannel;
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
  ///
  /// Only restores the holder it actually removed: calling exempt when nobody
  /// held protection previously left protection STUCK ON forever, because the
  /// unconditional enable() added a holder nothing releases.
  static Future<T> exempt<T>(Future<T> Function() action) async {
    final wasHeld = _holders > 0;
    if (wasHeld) disable();
    try {
      return await action();
    } finally {
      if (wasHeld) enable();
    }
  }

  static Future<void> _set(bool on) async {
    try {
      await _channel.invokeMethod<void>('setSecure', {'on': on});
    } on MissingPluginException {
      // Desktop: nothing to set.
    } on PlatformException catch (e) {
      // Native refused or errored. Protection is not silently assumed: log
      // it, so a screenshot-protection failure is at least diagnosable.
      if (kDebugMode) debugPrint('setSecure($on) failed: $e');
    } catch (e) {
      if (kDebugMode) debugPrint('setSecure($on) threw: $e');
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
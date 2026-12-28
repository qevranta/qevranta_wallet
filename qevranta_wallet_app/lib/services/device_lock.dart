import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:path/path.dart' as p;

import 'paths.dart';
import 'security.dart';

/// Persisted choice for the device-credential app lock. Absent means "not yet
/// chosen": the lock then defaults to on, but only on a device with a credential.
class DeviceLockStore {
  DeviceLockStore._();

  static File get _file => File(p.join(AppPaths.walletDir, 'device_lock.json'));

  static bool? load() {
    try {
      if (!_file.existsSync()) return null;
      final j = jsonDecode(_file.readAsStringSync()) as Map<String, dynamic>;
      return j['enabled'] as bool?;
    } catch (_) {
      return null;
    }
  }

  static void save(bool enabled) {
    AppPaths.writeAtomic(_file, jsonEncode({'enabled': enabled}));
  }
}

/// App-level device-credential lock (Android only).
///
/// Two layers:
///  - cover: set when the app is backgrounded. It hides the screen from the
///    recents thumbnail and is removed on return, with no prompt.
///  - locked: set on cold start, or after the app has been in the background
///    for at least [timeout]. It needs the device credential to clear.
///
/// Unknown device state (a native error) never disables the lock. Only a
/// definite "no credential" does, so a transient error cannot silently turn the
/// lock off. Unlocking the app decrypts nothing: each wallet keeps its own
/// passphrase.
class DeviceLock extends ChangeNotifier {
  DeviceLock._();

  static final DeviceLock instance = DeviceLock._();

  static const Duration timeout = Duration(seconds: 60);

  /// Only Android has a device-credential prompt wired up.
  static bool get supported => Platform.isAndroid;

  bool _enabled = false;
  bool _cover = false;
  bool _locked = false;
  DateTime? _backgroundedAt;

  bool get enabled => _enabled;
  bool get locked => _locked;

  /// True when the overlay should be drawn at all.
  bool get covering => _cover || _locked;

  /// Call once at startup, after AppPaths.init(). On a cold start the lock is
  /// engaged when it is enabled. An unknown device state keeps it engaged.
  static Future<void> init() async {
    if (!supported) return;
    final secure = await DeviceAuth.isDeviceSecure();
    final stored = DeviceLockStore.load();
    final on = secure != false && (stored ?? true);
    instance._setInitial(on);
  }

  void _setInitial(bool on) {
    _enabled = on;
    _locked = on;
    notifyListeners();
  }

  /// Test-only: sets the lock state directly, without the device credential.
  /// Lets widget tests put the lock into the locked state on desktop, where
  /// there is no credential channel.
  @visibleForTesting
  void debugSet({required bool enabled, required bool locked}) {
    _enabled = enabled;
    _locked = locked;
    _cover = false;
    notifyListeners();
  }

  void onBackground() {
    if (!supported) return;
    _backgroundedAt = DateTime.now();
    _cover = true;
    notifyListeners();
  }

  Future<void> onForeground() async {
    if (!supported) return;
    // Compute the lock state FIRST, then lift the cover. If the cover went
    // first, a failed or slow credential check would briefly expose the app.
    final since = _backgroundedAt;
    var shouldLock = false;
    if (_enabled) {
      try {
        final secure = await DeviceAuth.isDeviceSecure();
        if (secure == false) {
          // Definitely no credential now, so the lock cannot be honoured. Stop
          // enforcing it rather than lock the user out of their own wallet.
          _enabled = false;
        } else if (since != null &&
            DateTime.now().difference(since) >= timeout) {
          shouldLock = true;
        }
      } catch (_) {
        // Unknown device state: keep the cover in force for this resume.
        // Never silently clear the lock on an error.
        shouldLock = true;
      }
    }
    _backgroundedAt = null;
    _locked = _locked || shouldLock;
    _cover = false;
    notifyListeners();
  }

  /// Clear the lock with the device credential. Returns true when cleared.
  Future<bool> unlock() async {
    if (!_locked) return true;
    final ok = await SystemUi.run(() => DeviceAuth.confirm(
          title: 'Unlock Qevranta Wallet',
          body: 'Confirm with your device PIN, pattern, or password',
        ));
    if (ok) {
      _locked = false;
      notifyListeners();
      return true;
    }
    // A cancelled prompt keeps the lock. Only a definite "no credential" releases
    // it, so a user who has removed their PIN is not locked out.
    final secure = await DeviceAuth.isDeviceSecure();
    if (secure == false) {
      _enabled = false;
      _locked = false;
      notifyListeners();
      return true;
    }
    return false;
  }

  /// Turn the lock on or off. Both directions need the device credential, so a
  /// person holding an unlocked phone cannot switch the lock off.
  /// Returns null on success, or a message explaining why nothing changed.
  Future<String?> setEnabled(bool on) async {
    if (on == _enabled) return null;
    final secure = await DeviceAuth.isDeviceSecure();
    if (secure == null) {
      return 'Could not check the device credential. Try again.';
    }
    if (secure == false) {
      return 'Set a device PIN, pattern, or password first.';
    }
    final ok = await SystemUi.run(() => DeviceAuth.confirm(
          title: on ? 'Turn on app lock' : 'Turn off app lock',
          body: 'Confirm with your device credential',
        ));
    if (!ok) return 'Not changed: device confirmation was cancelled.';
    // Persist FIRST, then flip the in-memory flag, so a failed save cannot
    // leave memory and disk disagreeing.
    try {
      DeviceLockStore.save(on);
    } catch (e) {
      return 'Could not save the setting: $e';
    }
    _enabled = on;
    notifyListeners();
    return null;
  }
}
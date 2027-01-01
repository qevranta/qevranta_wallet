import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../services/clipboard_guard.dart';
import '../services/device_lock.dart';
import '../services/wallet_service.dart';
import 'lock_overlay.dart';

/// Wraps the Navigator from MaterialApp.builder. Every route and dialog sits
/// beneath the lock layer, so this one wrapper covers the whole app.
///
/// While the app is covered or locked, the app beneath is excluded from:
///  - pointer hit-testing (AbsorbPointer: no taps reach any control),
///  - the semantics tree (ExcludeSemantics: an accessibility service cannot
///    drive controls it cannot see),
///  - keyboard focus (ExcludeFocus: no focus lands under the lock).
/// The lock overlay itself sits ABOVE this stack and stays interactive: it
/// is an opaque Listener, so its own Unlock button still receives taps.
class LockShell extends StatefulWidget {
  const LockShell({
    super.key,
    required this.navigatorKey,
    required this.child,
  });

  final GlobalKey<NavigatorState> navigatorKey;
  final Widget child;

  @override
  State<LockShell> createState() => _LockShellState();
}

class _LockShellState extends State<LockShell> {
  bool _wasLocked = false;

  @override
  void initState() {
    super.initState();
    _wasLocked = DeviceLock.instance.locked;
    DeviceLock.instance.addListener(_onLockChanged);
  }

  @override
  void dispose() {
    DeviceLock.instance.removeListener(_onLockChanged);
    super.dispose();
  }

  /// On the move into the locked state, close every route above the root and
  /// drop focus, so no send form or revealed secret stays open under the lock.
  ///
  /// Also closes the wallet in Rust: the decrypted keys otherwise stay in
  /// memory while the app is locked. The user re-enters the wallet passphrase
  /// to open it again (the same as the Home lock button does).
  void _onLockChanged() {
    final locked = DeviceLock.instance.locked;
    if (locked && !_wasLocked) {
      FocusManager.instance.primaryFocus?.unfocus();
      unawaited(ClipboardGuard.clearNow());
      // A failed close must not surface as an unhandled async error on the lock path.
      unawaited(WalletService.close().catchError((_) => ''));
      WidgetsBinding.instance.addPostFrameCallback((_) {
        widget.navigatorKey.currentState?.popUntil((r) => r.isFirst);
      });
    }
    _wasLocked = locked;
  }

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: DeviceLock.instance,
      builder: (context, _) {
        final covering = DeviceLock.instance.covering;
        return Stack(
          fit: StackFit.expand,
          children: [
            ExcludeSemantics(
              excluding: covering,
              child: ExcludeFocus(
                excluding: covering,
                child: AbsorbPointer(
                  absorbing: covering,
                  child: widget.child,
                ),
              ),
            ),
            if (covering) const Positioned.fill(child: LockOverlay()),
          ],
        );
      },
    );
  }
}

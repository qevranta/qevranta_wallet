import 'package:material_ui/material_ui.dart';

import '../services/device_lock.dart';

/// Wrap the root route in main.dart. While locked, the system back gesture
/// cannot pop this route, so it cannot exit the app. Routes pushed above it
/// are closed by LockShell when the lock engages.
class LockGate extends StatelessWidget {
  const LockGate({super.key, required this.child});

  final Widget child;

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: DeviceLock.instance,
      builder: (context, _) {
        return PopScope(
          canPop: !DeviceLock.instance.locked,
          child: child,
        );
      },
    );
  }
}

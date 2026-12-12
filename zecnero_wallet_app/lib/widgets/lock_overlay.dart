import 'package:material_ui/material_ui.dart';

import '../services/device_lock.dart';

const Color _lockBackground = Color(0xFF0E0E12);

/// Full-screen cover drawn above the whole app. It hides the screen while the
/// app is in the background (cover) and asks for the device credential when the
/// lock is engaged (locked). It is drawn from MaterialApp.builder, so it also
/// covers open dialogs and every route.
class LockOverlay extends StatefulWidget {
  const LockOverlay({super.key});

  @override
  State<LockOverlay> createState() => _LockOverlayState();
}

class _LockOverlayState extends State<LockOverlay> {
  bool _prompting = false;

  @override
  void initState() {
    super.initState();
    DeviceLock.instance.addListener(_onChanged);
    if (DeviceLock.instance.locked) _promptSoon();
  }

  @override
  void dispose() {
    DeviceLock.instance.removeListener(_onChanged);
    super.dispose();
  }

  void _onChanged() {
    if (!mounted) return;
    setState(() {});
    if (DeviceLock.instance.locked) _promptSoon();
  }

  void _promptSoon() {
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) _unlock();
    });
  }

  Future<void> _unlock() async {
    if (_prompting) return;
    _prompting = true;
    try {
      await DeviceLock.instance.unlock();
    } finally {
      _prompting = false;
      if (mounted) setState(() {});
    }
  }

  @override
  Widget build(BuildContext context) {
    final lock = DeviceLock.instance;
    if (!lock.covering) return const SizedBox.shrink();
    return ColoredBox(
      color: _lockBackground,
      child: SafeArea(
        child: Center(
          child: lock.locked
              ? Column(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    const Icon(Icons.lock_outline, size: 64, color: Colors.white70),
                    const SizedBox(height: 16),
                    const Text('Wallet locked', style: TextStyle(fontSize: 20)),
                    const SizedBox(height: 24),
                    FilledButton(
                      onPressed: _prompting ? null : _unlock,
                      child: const Text('Unlock'),
                    ),
                  ],
                )
              : const SizedBox.shrink(),
        ),
      ),
    );
  }
}
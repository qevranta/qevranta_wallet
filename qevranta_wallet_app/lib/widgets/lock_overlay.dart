import 'package:material_ui/material_ui.dart';

import '../services/device_lock.dart';

const Color _lockBackground = Color(0xFF0E0E12);

/// The lock layer. LockShell places it above the app only while the app is
/// covered or locked. Tap handling: the overlay is an opaque Listener, so a
/// tap on ANY point of it terminates hit-testing here and never reaches the
/// app beneath -- children (the Unlock button) are hit-tested first and so
/// keep receiving their own taps.
class LockOverlay extends StatefulWidget {
  const LockOverlay({super.key});

  @override
  State<LockOverlay> createState() => _LockOverlayState();
}

class _LockOverlayState extends State<LockOverlay> {
  bool _prompting = false;
  String _message = '';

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
      if (mounted && DeviceLock.instance.locked) _unlock();
    });
  }

  Future<void> _unlock() async {
    if (_prompting) return;
    setState(() {
      _prompting = true;
      _message = '';
    });
    try {
      final ok = await DeviceLock.instance.unlock();
      if (mounted && !ok) {
        setState(() => _message = 'Unlock cancelled. Tap Unlock to try again.');
      }
    } finally {
      if (mounted) setState(() => _prompting = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final lock = DeviceLock.instance;
    return Listener(
      // Opaque: a tap anywhere on the overlay stops HERE and never reaches
      // the app underneath. Children are hit-tested before this widget
      // claims the hit, so the Unlock button still gets its own taps.
      behavior: HitTestBehavior.opaque,
      child: ColoredBox(
        color: _lockBackground,
        child: SafeArea(
          child: lock.locked
              ? _lockedContent()
              : const SizedBox.expand(),
        ),
      ),
    );
  }

  Widget _lockedContent() {
    return Center(
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          const Icon(Icons.lock_outline, size: 64, color: Colors.white70),
          const SizedBox(height: 16),
          Semantics(
            header: true,
            liveRegion: true,
            child: const Text(
              'Wallet locked',
              style: TextStyle(fontSize: 20, color: Colors.white),
            ),
          ),
          if (_message.isNotEmpty) ...[
            const SizedBox(height: 12),
            Semantics(
              liveRegion: true,
              child: Text(
                _message,
                textAlign: TextAlign.center,
                style: const TextStyle(fontSize: 13, color: Colors.white70),
              ),
            ),
          ],
          const SizedBox(height: 24),
          FilledButton(
            onPressed: _prompting ? null : _unlock,
            child: const Text('Unlock'),
          ),
        ],
      ),
    );
  }
}

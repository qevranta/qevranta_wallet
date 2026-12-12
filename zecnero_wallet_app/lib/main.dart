import 'dart:io';

import 'package:material_ui/material_ui.dart';

import 'screens/picker.dart';
import 'services/device_lock.dart';
import 'services/paths.dart';
import 'services/security.dart';
import 'services/wallet_service.dart';
import 'services/wallet_store.dart';
import 'src/rust/frb_generated.dart';
import 'widgets/lock_overlay.dart';

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  await RustLib.init();
  await AppPaths.init();
  // Device-credential lock: engaged on cold start when enabled (Android only).
  await DeviceLock.init();

  // Killswitch boot enforcement: apply the persisted node selection (Tor ON by
  // default) before any wallet operation, and start Tor when the config needs
  // it. Traffic fails closed until Tor reports connected. bootTor does not wait
  // for connected, so a slow cold bootstrap never delays the first frame.
  await WalletService.bootTor();

  runApp(const QevrantaWalletApp());
}

const kDark = Color(0xFF0E0E12);
const kCard = Color(0xFF1A1A22);
const kAccent = Color(0xFF6C5CE7);

/// App-level lifecycle owner. Tor must never outlive the app window, and must
/// restart when the app returns. The device lock is driven from here too.
class QevrantaWalletApp extends StatefulWidget {
  const QevrantaWalletApp({super.key});

  @override
  State<QevrantaWalletApp> createState() => _QevrantaWalletAppState();
}

class _QevrantaWalletAppState extends State<QevrantaWalletApp> {
  late final AppLifecycleListener _lifecycle;

  @override
  void initState() {
    super.initState();
    _lifecycle = AppLifecycleListener(
      onResume: _onResumed,
      onPause: _onPaused,
      onDetach: _onDetached,
    );
  }

  @override
  void dispose() {
    _lifecycle.dispose();
    super.dispose();
  }

  Future<void> _onResumed() async {
    // Returning from our own system dialog is not a resume from background.
    if (SystemUi.active) return;
    await DeviceLock.instance.onForeground();
    if (!NodeStore.load().useTor) return;
    // Tor was stopped on pause and restarts on a NEW ephemeral port, so the
    // node config is re-applied once it reaches connected. bootTor does that.
    await WalletService.bootTor();
  }

  Future<void> _onPaused() async {
    if (SystemUi.active) return;
    DeviceLock.instance.onBackground();
    if (Platform.isAndroid || Platform.isIOS) {
      try {
        await WalletService.stopTorClient();
      } catch (_) {}
    }
  }

  Future<void> _onDetached() async {
    try {
      await WalletService.stopTorClient();
    } catch (_) {}
  }

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: 'Qevranta Wallet',
      debugShowCheckedModeBanner: false,
      theme: ThemeData.dark(useMaterial3: true).copyWith(
        scaffoldBackgroundColor: kDark,
        colorScheme: const ColorScheme.dark(primary: kAccent),
      ),
      // The lock overlay sits above the whole navigator, so it covers every
      // route and every open dialog.
      builder: (context, child) => Stack(
        fit: StackFit.expand,
        children: [
          child ?? const SizedBox.shrink(),
          const LockOverlay(),
        ],
      ),
      home: const PickerScreen(),
    );
  }
}
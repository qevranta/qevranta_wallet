import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:qevranta_wallet_app/services/clipboard_guard.dart';
import 'package:qevranta_wallet_app/services/device_lock.dart';
import 'package:qevranta_wallet_app/widgets/lock_gate.dart';
import 'package:qevranta_wallet_app/widgets/lock_shell.dart';

/// Lock-layer tests (the three layers from the security review):
///
///   1. DEFENSE: a tap on EMPTY overlay space (away from the lock column)
///      must not fall through to the app beneath. The pre-fix overlay let
///      such taps pass to whatever sat underneath.
///   2. DEFENSE: the app's controls must be gone from the semantics tree
///      while covered, so an accessibility service cannot drive them. The
///      pre-fix overlay painted over the app but left the semantics alive.
///   3. CONTROL: the Unlock button itself must still be tappable through
///      the overlay. This tells a vulnerable build (overlay absorbing its
///      own children) apart from a fixed one.
///   4. The system back gesture must not pop the root route while locked.
///   5. A cancelled unlock prompt says so, instead of leaving a dead button.
///
/// DeviceLock.debugSet puts the lock into the locked state without a real
/// device credential (there is none on the test/desktop channel).
///
/// The security channel is MOCKED in every lock test: an unmocked
/// MethodChannel future never completes in the test VM, which would leave
/// DeviceAuth.confirm's 2-minute timeout timer pending at teardown and
/// fail the binding's !timersPending invariant. The mock models "device
/// has a credential, user declined the prompt" -- so unlocks fail closed
/// and the lock stays engaged, which is exactly the path these tests need.
void main() {
  final navKey = GlobalKey<NavigatorState>();
  const securityChannel = MethodChannel('net.qevranta.wallet/security');

  /// Mocks the native security channel: every credential prompt is
  /// DECLINED, and the device always reports having a credential. A decline
  /// is therefore a user cancel, not a "no credential on device" event.
  void installSecurityMocks(WidgetTester tester) {
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        securityChannel, (call) async {
      switch (call.method) {
        case 'isDeviceSecure':
          return true;
        case 'confirmDeviceCredential':
          return false;
        case 'setSecure':
          return null;
        default:
          return null;
      }
    });
    addTearDown(() => tester.binding.defaultBinaryMessenger
        .setMockMethodCallHandler(securityChannel, null));
  }

  // The app beneath the lock: a full-screen tap counter (so ANY falling-
  // through tap is detected, not just one over a small control) plus a
  // labelled control for the semantics assertions.
  Widget harness({void Function()? onTap}) {
    return MaterialApp(
      navigatorKey: navKey,
      builder: (context, child) => LockShell(
        navigatorKey: navKey,
        child: child ?? const SizedBox.shrink(),
      ),
      home: LockGate(
        child: Scaffold(
          body: GestureDetector(
            // Opaque: the detector itself covers the whole screen, so any
            // pointer that reaches it is counted, wherever it lands.
            behavior: HitTestBehavior.opaque,
            onTap: onTap,
            child: const Align(
              alignment: AlignmentDirectional.topStart,
              child: Text('corner button'),
            ),
          ),
        ),
      ),
    );
  }

  setUp(() {
    DeviceLock.instance.debugSet(enabled: true, locked: true);
  });

  tearDown(() {
    DeviceLock.instance.debugSet(enabled: false, locked: false);
  });

  testWidgets('locked: the overlay draws above the app and covers it',
      (tester) async {
    installSecurityMocks(tester);
    await tester.pumpWidget(harness());
    // Two pumps: the second drains the auto-prompted unlock that the mock
    // answers (declined), so no timer is left in flight at teardown.
    await tester.pump();
    await tester.pump();

    expect(DeviceLock.instance.covering, isTrue,
        reason: 'lock is set, so the app must be covered');
    expect(find.text('Wallet locked'), findsOneWidget,
        reason: 'the overlay is above the app and visible');
  });

  testWidgets(
      'defense 1: a tap on empty lock space does not fall through to the app',
      (tester) async {
    installSecurityMocks(tester);
    var appTaps = 0;
    await tester.pumpWidget(harness(onTap: () => appTaps++));
    await tester.pump();
    await tester.pump();

    // A point in EMPTY lock space: bottom-right of the 800x600 test window,
    // away from the centered lock column (center 400,300, roughly +/-150).
    await tester.tapAt(const Offset(750, 550));
    await tester.pump();

    expect(appTaps, 0,
        reason: 'a tap on empty overlay space must terminate at the overlay, '
            'never reach the full-screen control underneath');
  });

  testWidgets(
      'defense 2: covered app controls are excluded from the semantics tree',
      (tester) async {
    installSecurityMocks(tester);
    final semantics = tester.ensureSemantics();
    await tester.pumpWidget(harness());
    await tester.pump();
    await tester.pump();

    expect(find.bySemanticsLabel('corner button'), findsNothing,
        reason: 'app controls must not be reachable by accessibility services');
    expect(find.bySemanticsLabel('Wallet locked'), findsOneWidget,
        reason: 'the lock itself stays announced to screen readers');
    semantics.dispose();
  });

  testWidgets(
      'control: the Unlock button is still tappable (the overlay does not '
      'swallow its own children)', (tester) async {
    installSecurityMocks(tester);
    await tester.pumpWidget(harness());
    await tester.pump();
    await tester.pump();

    expect(find.text('Unlock'), findsOneWidget);
    // Tap the button directly (not tapAt): this goes through hit testing,
    // so it proves the overlay is not absorbing its own children.
    await tester.tap(find.text('Unlock'));
    await tester.pump();

    // The tap triggered an unlock attempt. The mock declines every prompt
    // and the device reports having a credential, so the lock STAYS
    // engaged - exactly what fail-closed means. What matters here is that
    // the tap reached the BUTTON, as the next test's cancel message proves.
    expect(DeviceLock.instance.locked, isTrue,
        reason: 'a declined prompt must keep the lock engaged');
  });

  testWidgets('locked: the system back gesture cannot pop the root route',
      (tester) async {
    installSecurityMocks(tester);
    await tester.pumpWidget(harness());
    await tester.pump();
    await tester.pump();

    expect(navKey.currentState!.canPop(), isFalse,
        reason: 'LockGate must block back navigation out of the app while '
            'the lock is engaged');
  });

  testWidgets('a cancelled unlock prompt says so, instead of a dead button',
      (tester) async {
    installSecurityMocks(tester);
    await tester.pumpWidget(harness());
    await tester.pump();
    await tester.pump();

    await tester.tap(find.text('Unlock'));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 300));

    expect(find.text('Unlock cancelled. Tap Unlock to try again.'),
        findsOneWidget,
        reason: 'a cancelled prompt must tell the user what to do next');
  });

  testWidgets('clipboard: clearNow retires the guard and clears the board',
      (tester) async {
    var cleared = false;
    // Flutter's clipboard lives on the shared platform channel: the method
    // names are Clipboard.setData / Clipboard.getData, not a separate
    // SystemChannels.clipboard (which does not exist).
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        SystemChannels.platform, (call) async {
      if (call.method == 'Clipboard.setData') {
        final args = call.arguments as Map?;
        final text = args == null ? null : args['text'] as String?;
        if (text != null && text.isEmpty) cleared = true;
        return null;
      }
      if (call.method == 'Clipboard.getData') {
        return {'text': 'some-copied-address'};
      }
      return null;
    });
    addTearDown(() => tester.binding.defaultBinaryMessenger
        .setMockMethodCallHandler(SystemChannels.platform, null));

    await ClipboardGuard.copy('some-copied-address');
    expect(ClipboardGuard.hasActiveCopy(), isTrue);

    await ClipboardGuard.clearNow();
    expect(ClipboardGuard.hasActiveCopy(), isFalse,
        reason: 'clearNow retires the guard record');
    expect(cleared, isTrue,
        reason: 'clearNow wipes the clipboard because it still held our copy');
  });
}

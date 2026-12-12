import 'dart:io';

import 'package:material_ui/material_ui.dart';

import 'security.dart';
import 'wallet_service.dart';

/// Re-authentication for sending, checked immediately before broadcast.
///  - Android with a device credential: the system prompt. A cancel is final.
///  - Otherwise (desktop, or Android with no credential or an unknown state):
///    the wallet passphrase, checked against the open wallet.
/// Fails closed: a cancelled, wrong, or unavailable check returns false.
class SendAuth {
  SendAuth._();

  static Future<bool> confirm(
    BuildContext context, {
    required String amountZmr,
  }) async {
    if (Platform.isAndroid) {
      final secure = await DeviceAuth.isDeviceSecure();
      if (secure == true) {
        return SystemUi.run(() => DeviceAuth.confirm(
              title: 'Confirm send',
              body: 'Authorise sending $amountZmr ZMR',
            ));
      }
    }
    if (!context.mounted) return false;
    return _passphraseDialog(context, amountZmr);
  }

  static Future<bool> _passphraseDialog(
    BuildContext context,
    String amountZmr,
  ) async {
    final c = TextEditingController();
    final entered = await showDialog<String>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: const Text('Confirm send'),
        content: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text('Enter your wallet passphrase to authorise $amountZmr ZMR.'),
            const SizedBox(height: 12),
            TextField(
              controller: c,
              obscureText: true,
              autofocus: true,
              decoration: const InputDecoration(
                labelText: 'Wallet passphrase',
                border: OutlineInputBorder(),
              ),
            ),
          ],
        ),
        actions: [
          TextButton(
              onPressed: () => Navigator.pop(ctx),
              child: const Text('Cancel')),
          FilledButton(
              onPressed: () => Navigator.pop(ctx, c.text),
              child: const Text('Authorise')),
        ],
      ),
    );
    WidgetsBinding.instance.addPostFrameCallback((_) => c.dispose());
    if (entered == null || entered.isEmpty) return false;
    return WalletService.verifyPassphrase(entered);
  }
}
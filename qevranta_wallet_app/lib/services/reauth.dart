import 'dart:io';

import 'package:material_ui/material_ui.dart';

import 'security.dart';
import 'wallet_service.dart';
import 'wallet_store.dart';

/// Re-authentication for sending, checked immediately before broadcast.
///
/// Authorisation policy (Settings toggle, default ON = wallet passphrase):
///  - requirePassphrase ON: the wallet passphrase is always the check.
///  - requirePassphrase OFF: on Android with a device credential, the system
///    prompt is used instead, so a mobile user does not retype the passphrase
///    to send. Everywhere else (desktop, or no device credential) the wallet
///    passphrase is still required.
/// Fails closed: a cancelled, wrong, or unavailable check returns false.
class SendAuth {
  SendAuth._();

  /// True when the wallet passphrase is required for a send (the default).
  static bool get requirePassphrase => SendAuthStore.load().requirePassphrase;

  static Future<bool> confirm(
    BuildContext context, {
    required String amount,
    required String ticker,
    required String recipient,
  }) async {
    // First and last characters of the recipient, so the authorisation
    // prompt is bound to WHOM the money goes to, not just how much. Shown
    // beside the full address in the dialog; the device-credential prompt
    // carries it in the body text.
    final hint = recipient.length <= 8
        ? recipient
        : '${recipient.substring(0, 4)}...${recipient.substring(recipient.length - 4)}';
    // Device credential IS the chosen send check on Android when the wallet
    // passphrase is not required.
    if (!requirePassphrase && Platform.isAndroid) {
      final secure = await DeviceAuth.isDeviceSecure();
      if (secure == true) {
        return SystemUi.run(() => DeviceAuth.confirm(
              title: 'Confirm send',
              body: 'Authorise sending $amount $ticker to $hint',
            ));
      }
    }
    if (!context.mounted) return false;
    return _passphraseDialog(
      context,
      title: 'Confirm send',
      text: 'Enter your wallet passphrase to authorise $amount $ticker '
          'to $hint.',
    );
  }

  /// Passphrase check before the wallet's node is changed. A node change redirects every
  /// wallet query, so it needs the same check as a send. Always the wallet passphrase.
  static Future<bool> confirmNodeChange(
    BuildContext context, {
    required String nodeUrl,
  }) async {
    if (!context.mounted) return false;
    return _passphraseDialog(
      context,
      title: 'Confirm node change',
      text: 'Enter your wallet passphrase to point the wallet at $nodeUrl.',
    );
  }

  static Future<bool> _passphraseDialog(
    BuildContext context, {
    required String title,
    required String text,
  }) async {
    final c = TextEditingController();
    final entered = await showDialog<String>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text(title),
        content: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(text),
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
    final error = await WalletService.verifyPassphrase(entered);
    if (error != null && context.mounted) {
      ScaffoldMessenger.maybeOf(context)?.showSnackBar(SnackBar(content: Text(error)));
    }
    return error == null;
  }
}
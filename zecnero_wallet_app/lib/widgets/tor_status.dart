import 'package:material_ui/material_ui.dart';

import '../services/wallet_service.dart';

/// Label and colour for each Tor state. Shared by Home and Settings.
(String, Color) torPillLabel(TorState? state) {
  return switch (state) {
    TorState.connected => ('Connected', Colors.greenAccent),
    TorState.connecting => ('Connecting', Colors.amberAccent),
    TorState.off => ('Off', Colors.orangeAccent),
    TorState.blocked => ('Blocked', Colors.redAccent),
    TorState.error => ('Error', Colors.redAccent),
    null => ('Checking', Colors.white54),
  };
}

/// Small coloured label showing the current Tor state.
class TorStatusPill extends StatelessWidget {
  final TorSummary? summary;
  const TorStatusPill({super.key, required this.summary});

  @override
  Widget build(BuildContext context) {
    final (label, color) = torPillLabel(summary?.state);
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 4),
      decoration: BoxDecoration(
        color: color.withValues(alpha: 0.15),
        borderRadius: BorderRadius.circular(999),
        border: Border.all(color: color),
      ),
      child: Text(
        'Tor: $label',
        style: TextStyle(color: color, fontSize: 12, fontWeight: FontWeight.w600),
      ),
    );
  }
}

/// Shown on Home while traffic is blocked or Tor needs attention.
class TorBanner extends StatelessWidget {
  final TorSummary summary;
  final VoidCallback onOpenSettings;
  const TorBanner({
    super.key,
    required this.summary,
    required this.onOpenSettings,
  });

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: const EdgeInsets.all(12),
      decoration: BoxDecoration(
        color: Colors.redAccent.withValues(alpha: 0.12),
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: Colors.redAccent),
      ),
      child: Row(
        children: [
          const Icon(Icons.shield_outlined, color: Colors.redAccent, size: 20),
          const SizedBox(width: 10),
          Expanded(
            child: Text(summary.detail, style: const TextStyle(fontSize: 13)),
          ),
          TextButton(onPressed: onOpenSettings, child: const Text('Settings')),
        ],
      ),
    );
  }
}
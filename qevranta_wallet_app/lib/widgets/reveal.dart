import 'dart:async';
import 'package:material_ui/material_ui.dart';
import '../services/clipboard_guard.dart';

/// Masks a sensitive string behind a tap-to-reveal, with optional auto-hide.
/// Copy goes through ClipboardGuard only: the value is not user-selectable,
/// so the OS long-press menu can never copy it around the 45-second clear.
class RevealText extends StatefulWidget {
  final String data;

  /// Whether the value hides again automatically 15 seconds after reveal.
  final bool autoHide;

  /// SECRETS (viewing keys, seeds) must pass false: the default masked view
  /// is FULLY hidden, because even a few characters of a private key are a
  /// leak visible in screenshots before any tap. Public values (addresses)
  /// may pass true to show a partial hint while hidden.
  final bool showHintWhileHidden;

  const RevealText({
    super.key,
    required this.data,
    this.autoHide = true,
    this.showHintWhileHidden = false,
  });

  @override
  State<RevealText> createState() => _RevealTextState();
}

class _RevealTextState extends State<RevealText> {
  bool _revealed = false;
  Timer? _t;

  String get _masked {
    if (!widget.showHintWhileHidden) return '••••••';
    final d = widget.data;
    // The hint shows 10 + 6 characters, so a shorter value would be shown whole: hide it.
    if (d.length < 17) return '••••';
    return '${d.substring(0, 10)}...${d.substring(d.length - 6)}';
  }

  void _toggle() {
    setState(() => _revealed = !_revealed);
    _t?.cancel();
    if (widget.autoHide && _revealed) {
      _t = Timer(const Duration(seconds: 15), () {
        if (mounted) setState(() => _revealed = false);
      });
    }
  }

  Future<void> _copy() async {
    // Copy is a deliberate act through the guard (auto-clears in 45s); it is
    // the ONLY way out, because the text itself is not selectable.
    await ClipboardGuard.copy(widget.data);
    if (mounted) {
      ScaffoldMessenger.of(context).showSnackBar(
        const SnackBar(
            content: Text('Copied (auto-clears in 45s)'),
            duration: Duration(seconds: 2)),
      );
    }
  }

  @override
  void dispose() {
    _t?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return GestureDetector(
      onTap: _toggle,
      child: Row(
        children: [
          Expanded(
            // Not SelectableText: long-press OS copy would bypass the
            // clipboard guard. Plain Text has no selection UI at all.
            child: Semantics(
              label: _revealed
                  ? null
                  : 'Hidden value. Tap to reveal, then use the copy button '
                      'to copy it.',
              child: Text(
                _revealed ? widget.data : _masked,
                style: TextStyle(
                  fontSize: 12,
                  fontFamily: 'monospace',
                  color: _revealed ? Colors.white : Colors.white54,
                ),
              ),
            ),
          ),
          const SizedBox(width: 8),
          if (_revealed)
            IconButton(
              icon: const Icon(Icons.copy, size: 16),
              color: Colors.white54,
              tooltip: 'Copy',
              onPressed: _copy,
            ),
          Icon(
            _revealed ? Icons.visibility_off : Icons.visibility,
            size: 16,
            color: Colors.white54,
          ),
        ],
      ),
    );
  }
}

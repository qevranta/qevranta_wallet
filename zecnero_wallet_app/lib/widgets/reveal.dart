import 'dart:async';
import 'package:material_ui/material_ui.dart';
import '../services/clipboard_guard.dart';

/// Masks a sensitive string (address) behind a tap-to-reveal, with optional
/// auto-hide. Also offers a deliberate Copy action (which auto-clears).
class RevealText extends StatefulWidget {
  final String data;
  final bool autoHide;
  const RevealText({super.key, required this.data, this.autoHide = true});

  @override
  State<RevealText> createState() => _RevealTextState();
}

class _RevealTextState extends State<RevealText> {
  bool _revealed = false;
  Timer? _t;

  String get _masked {
    final d = widget.data;
    if (d.length <= 12) return '••••';
    return '${d.substring(0, 10)}…${d.substring(d.length - 6)}';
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
    // Only allow copy once revealed — copying is a deliberate act.
    await ClipboardGuard.copy(widget.data);
    if (mounted) {
      ScaffoldMessenger.of(context).showSnackBar(
        const SnackBar(
            content: Text('Address copied (auto-clears in 45s)'),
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
            child: SelectableText(
              _revealed ? widget.data : _masked,
              style: TextStyle(
                fontSize: 12,
                fontFamily: 'monospace',
                color: _revealed ? Colors.white : Colors.white54,
              ),
            ),
          ),
          const SizedBox(width: 8),
          if (_revealed)
            IconButton(
              icon: const Icon(Icons.copy, size: 16),
              color: Colors.white54,
              tooltip: 'Copy address',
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

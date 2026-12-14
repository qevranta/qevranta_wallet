import 'package:material_ui/material_ui.dart';
import 'package:qr_flutter/qr_flutter.dart';
import '../services/wallet_service.dart';
import '../widgets/reveal.dart';

class ReceiveScreen extends StatefulWidget {
  const ReceiveScreen({super.key});

  @override
  State<ReceiveScreen> createState() => _ReceiveScreenState();
}

class _ReceiveScreenState extends State<ReceiveScreen> {
  String _address = '';
  String _status = 'Generating fresh address…';
  bool _busy = false;

  @override
  void initState() {
    super.initState();
    _load();
  }

  Future<void> _load() async {
    setState(() {
      _busy = true;
      _status = 'Generating fresh address…';
    });
    try {
      final a = await WalletService.receiveAddress();
      if (!mounted) return;
      setState(() {
        _address = a;
        _status = 'A new shielded address for this payment. Refresh for another.';
      });
    } catch (e) {
      if (!mounted) return;
      setState(() => _status = 'Error: $e');
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(
        title: const Text('Receive'),
        actions: [
          IconButton(
            tooltip: 'Generate new address',
            icon: const Icon(Icons.refresh),
            onPressed: (_busy || _address.isEmpty) ? null : _load,
          ),
        ],
      ),
      body: Center(
        child: Padding(
          padding: const EdgeInsets.all(24),
          child: Column(mainAxisSize: MainAxisSize.min, children: [
            if (_busy && _address.isEmpty)
              const CircularProgressIndicator()
            else if (_address.isNotEmpty) ...[
              QrImageView(
                data: _address,
                size: 220,
                backgroundColor: Colors.white,
              ),
              const SizedBox(height: 20),
              RevealText(data: _address),
            ],
            const SizedBox(height: 16),
            Text(_status,
                textAlign: TextAlign.center,
                style: const TextStyle(color: Colors.white70, fontSize: 12)),
            const Divider(height: 32),
            Row(
              mainAxisAlignment: MainAxisAlignment.center,
              children: [
                const Icon(Icons.construction,
                    size: 14, color: Colors.white54),
                const SizedBox(width: 6),
                Flexible(
                  child: Text(
                    'Mining pool payouts use a different address. '
                    'Find it in Settings > Mining.',
                    textAlign: TextAlign.center,
                    style:
                        const TextStyle(color: Colors.white54, fontSize: 11),
                  ),
                ),
              ],
            ),
          ]),
        ),
      ),
    );
  }
}

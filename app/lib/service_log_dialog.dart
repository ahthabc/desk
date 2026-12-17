import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'design.dart';
import 'desk_session.dart';

/// The controlled computer's service log, read once on opening and again on
/// request. The lines live in this dialog only: the server keeps none, and
/// closing the dialog drops them.
class ServiceLogDialog extends StatefulWidget {
  const ServiceLogDialog({
    super.key,
    required this.account,
    required this.device,
  });
  final DeskSession account;
  final Device device;

  @override
  State<ServiceLogDialog> createState() => _ServiceLogDialogState();
}

class _ServiceLogDialogState extends State<ServiceLogDialog> {
  String? _text, _error;
  bool _reading = false;

  @override
  void initState() {
    super.initState();
    _read();
  }

  Future<void> _read() async {
    if (_reading) return;
    setState(() {
      _reading = true;
      _error = null;
    });
    String? text, error;
    try {
      final lines = await widget.account.deviceLog(widget.device);
      text = lines.isEmpty ? '被控端没有记录' : lines.join('\n');
    } on DeskError catch (e) {
      error = e.message;
    }
    if (!mounted) return;
    setState(() {
      _reading = false;
      _error = error;
      // A failed second read keeps what the first one showed.
      _text = text ?? _text;
    });
  }

  Future<void> _copy() async {
    final text = _text;
    if (text == null) return;
    await Clipboard.setData(ClipboardData(text: text));
    if (!mounted) return;
    ScaffoldMessenger.of(context)
        .showSnackBar(const SnackBar(content: Text('已复制')));
  }

  @override
  Widget build(BuildContext context) {
    final text = _text;
    return AlertDialog(
      title: Text('服务日志 · ${widget.device.name}'),
      content: SizedBox(
        width: 760,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            if (_error != null)
              Padding(
                padding: const EdgeInsets.only(bottom: 12),
                child: Text(
                  _error!,
                  style: const TextStyle(color: Color(0xffb3261e)),
                ),
              ),
            if (text == null && _reading)
              const Padding(
                padding: EdgeInsets.symmetric(vertical: 32),
                child: Center(child: CircularProgressIndicator()),
              ),
            if (text != null)
              Flexible(
                child: Container(
                  constraints: const BoxConstraints(maxHeight: 420),
                  padding: const EdgeInsets.all(12),
                  decoration: BoxDecoration(
                    color: paper,
                    borderRadius: BorderRadius.circular(8),
                    border: Border.all(color: border),
                  ),
                  child: SingleChildScrollView(
                    child: SelectableText(
                      text,
                      style: const TextStyle(
                        fontFamily: 'monospace',
                        fontSize: 12,
                        height: 1.5,
                      ),
                    ),
                  ),
                ),
              ),
            const SizedBox(height: 12),
            const Text(
              '被控机系统服务最近的记录，时间为 UTC。内容不在服务器保存，每次调阅会记入操作日志。',
              style: TextStyle(color: muted, fontSize: 12),
            ),
          ],
        ),
      ),
      actions: [
        TextButton(
          onPressed: _reading ? null : _read,
          child: const Text('重新调阅'),
        ),
        TextButton(
          onPressed: text == null ? null : _copy,
          child: const Text('复制'),
        ),
        FilledButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('关闭'),
        ),
      ],
    );
  }
}

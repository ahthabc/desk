import 'dart:typed_data';

import 'package:material_ui/material_ui.dart';

import 'design.dart';
import 'desk_session.dart';
import 'server_trust.dart';

/// Settings that need no account: the server's address, the CA certificate it
/// is trusted by, and this machine's own device service.
///
/// Returns the server address for the sign-in form.
class ServerSettingsDialog extends StatefulWidget {
  const ServerSettingsDialog({
    super.key,
    required this.account,
    required this.server,
    this.pick = ServerTrust.pick,
    this.readPath = ServerTrust.fromPath,
    this.describe = describeCa,
    this.probe = probeServer,
    this.service,
  });
  final DeskSession account;
  final String server;
  final Future<ServerCa?> Function() pick;

  /// Reads the certificate from a path the user typed in, when no file dialog
  /// is used. Null for an empty path.
  final Future<ServerCa?> Function(String path) readPath;
  final List<CaInfo> Function(Uint8List pem) describe;
  final Future<Probe> Function(String origin, Uint8List? ca) probe;

  /// The device service section for the given server and CA. Null leaves it out.
  final Widget Function(String? server, Uint8List? ca)? service;

  @override
  State<ServerSettingsDialog> createState() => _ServerSettingsDialogState();
}

class _ServerSettingsDialogState extends State<ServerSettingsDialog> {
  late final _server = TextEditingController(text: widget.server);
  final _path = TextEditingController();
  ServerTrust get _trust => ServerTrust(widget.account.trustKey);
  // The field's text once it is an HTTPS origin; the CA is kept per origin.
  String? _origin;
  ServerCa? _ca;
  List<CaInfo>? _info;
  int _reading = 0;
  bool _busy = false;
  String? _error, _message;

  @override
  void initState() {
    super.initState();
    _server.addListener(_refresh);
    _refresh();
  }

  @override
  void dispose() {
    _server.dispose();
    _path.dispose();
    super.dispose();
  }

  void _refresh() {
    final String origin;
    try {
      origin = serverOrigin(_server.text);
    } on DeskError {
      // The CA belongs to an address; without one there is nothing to show.
      if (_origin != null) {
        setState(() {
          _origin = null;
          _ca = null;
          _info = null;
          _message = null;
        });
      }
      return;
    }
    if (origin != _origin) _read(origin);
  }

  Future<void> _read(String origin) async {
    final reading = ++_reading;
    ServerCa? ca;
    try {
      ca = await _trust.caFor(origin);
    } catch (_) {
      // Unreadable storage: nothing is trusted beyond the system roots.
    }
    if (reading != _reading || !mounted) return;
    setState(() {
      _origin = origin;
      _ca = ca;
      _info = ca == null ? null : _described(ca);
      _message = null;
    });
  }

  List<CaInfo>? _described(ServerCa ca) {
    try {
      return widget.describe(ca.pem);
    } catch (_) {
      return null;
    }
  }

  Future<void> _choose() => _accept(widget.pick);

  /// Trusts what [take] finds for the server in the address field. Only the
  /// file dialog answers null: it was closed without a file.
  Future<void> _accept(Future<ServerCa?> Function() take) async {
    final origin = _origin;
    if (origin == null || _busy) return;
    setState(() {
      _busy = true;
      _error = null;
      _message = null;
    });
    try {
      // What went wrong is said as it is: "cannot read" alone found nothing.
      final ServerCa ca;
      final List<CaInfo>? info;
      try {
        final found = await take();
        if (found == null) return;
        ca = found;
        info = _described(found);
      } on DeskError catch (e) {
        _error = e.message;
        return;
      } catch (e) {
        _error = '无法读取证书文件：${failureReason(e)}';
        return;
      }
      if (info == null) {
        _error = '无法读取证书信息，请重新安装客户端后再试';
        return;
      }
      if (info.isEmpty) {
        _error = '文件里没有证书，请选择 PEM 或 DER 格式的 CA 证书';
        return;
      }
      try {
        await _trust.set(origin, ca);
      } catch (e) {
        _error = '无法保存设置：${failureReason(e)}';
        return;
      }
      if (mounted) {
        setState(() {
          _ca = ca;
          _info = info;
        });
      }
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Future<void> _readPath() => _accept(() async {
    final path = _path.text.trim();
    if (path.isEmpty) throw const DeskError('请先填写证书文件的路径');
    return widget.readPath(path);
  });

  Future<void> _clear() async {
    final origin = _origin;
    if (origin == null || _busy) return;
    setState(() => _busy = true);
    try {
      await _trust.remove(origin);
      if (mounted) {
        setState(() {
          _ca = null;
          _info = null;
          _message = null;
        });
      }
    } catch (_) {
      _error = '无法保存设置。';
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Future<void> _probe() async {
    final origin = _origin;
    if (origin == null || _busy) return;
    setState(() {
      _busy = true;
      _message = null;
    });
    final result = await widget.probe(origin, _ca?.pem);
    if (!mounted) return;
    setState(() {
      _busy = false;
      _message = switch (result) {
        Probe.trusted => '连接成功，服务器证书受信任。',
        Probe.untrusted =>
          _ca == null
              ? '无法连接：服务器证书不受信任。它使用私有 CA 时，请选择该 CA 证书。'
              : '无法连接：证书仍不受信任，请检查所选 CA 证书是否与这台服务器匹配。',
        Probe.unreachable => '无法连接服务器，请检查地址、端口和网络。',
      };
    });
  }

  Widget _line(String label, String value, TextStyle small) => Padding(
    padding: const EdgeInsets.only(top: 6),
    child: Text.rich(
      TextSpan(
        text: '$label  ',
        style: small,
        children: [
          TextSpan(
            text: value,
            style: const TextStyle(color: ink),
          ),
        ],
      ),
    ),
  );

  @override
  Widget build(BuildContext context) {
    final origin = _origin, ca = _ca, info = _info;
    final small = const TextStyle(fontSize: 13, color: muted);
    final idle = !_busy && origin != null;
    return AlertDialog(
      scrollable: true,
      title: const Text('连接设置'),
      content: SizedBox(
        width: 520,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Text('无需登录账号，设置只保存在本机。', style: small),
            const SizedBox(height: 16),
            const FieldLabel('服务器地址'),
            TextField(
              controller: _server,
              enabled: !_busy,
              autocorrect: false,
              keyboardType: TextInputType.url,
              decoration: const InputDecoration(
                hintText: 'https://desk.example.com:8443',
              ),
            ),
            const SizedBox(height: 20),
            const FieldLabel('服务器证书'),
            Wrap(
              spacing: 8,
              children: [
                ChoiceChip(
                  label: const Text('使用系统信任'),
                  selected: origin != null && ca == null,
                  onSelected: _busy || ca == null ? null : (_) => _clear(),
                ),
                ChoiceChip(
                  label: const Text('自定义 CA 证书'),
                  selected: ca != null,
                  onSelected: !idle
                      ? null
                      : ca == null
                      ? (_) => _choose()
                      : null,
                ),
              ],
            ),
            if (origin == null)
              Padding(
                padding: const EdgeInsets.only(top: 10),
                child: Notice(
                  '请先填写 HTTPS 服务器地址，例如 https://desk.example.com:8443',
                ),
              ),
            if (ca != null) ...[
              const SizedBox(height: 10),
              Container(
                padding: const EdgeInsets.fromLTRB(14, 6, 6, 14),
                decoration: BoxDecoration(
                  border: Border.all(color: border),
                  borderRadius: BorderRadius.circular(10),
                ),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    Row(
                      children: [
                        const Icon(Icons.shield_outlined, size: 18),
                        const SizedBox(width: 8),
                        Expanded(
                          child: Text(
                            ca.name,
                            style: const TextStyle(fontWeight: FontWeight.w600),
                          ),
                        ),
                        TextButton(
                          onPressed: _busy ? null : _choose,
                          child: const Text('更换'),
                        ),
                        TextButton(
                          onPressed: _busy ? null : _clear,
                          child: const Text('清除'),
                        ),
                      ],
                    ),
                    for (final cert in info ?? const <CaInfo>[]) ...[
                      _line('主体', cert.subject, small),
                      _line('签发者', cert.issuer, small),
                      _line('有效期至', cert.expires, small),
                      Padding(
                        padding: const EdgeInsets.only(top: 6),
                        child: Text('SHA-256', style: small),
                      ),
                      SelectableText(
                        cert.sha256,
                        style: const TextStyle(
                          fontFamily: 'Consolas',
                          fontSize: 12,
                        ),
                      ),
                    ],
                    if (info == null || info.isEmpty)
                      Text('无法读取证书信息，请更换文件。', style: small),
                  ],
                ),
              ),
            ],
            const SizedBox(height: 8),
            // The other way in: no file dialog is needed, so it also works
            // where that dialog cannot be shown.
            TextField(
              controller: _path,
              enabled: !_busy,
              autocorrect: false,
              onSubmitted: (_) => _readPath(),
              decoration: InputDecoration(
                labelText: '证书文件路径',
                hintText: r'C:\cert\ca.crt',
                helperText: '选不了文件时，把证书文件的路径粘贴到这里再点读取',
                suffixIcon: IconButton(
                  tooltip: '读取',
                  onPressed: idle ? _readPath : null,
                  icon: const Icon(Icons.file_open_outlined, size: 20),
                ),
              ),
            ),
            const SizedBox(height: 8),
            Text('CA 证书只对该服务器地址生效，系统信任的证书照常可用。请与服务器管理员核对指纹后再信任。', style: small),
            const SizedBox(height: 12),
            Align(
              alignment: Alignment.centerLeft,
              child: OutlinedButton(
                onPressed: idle ? _probe : null,
                child: Text(_busy ? '请稍候…' : '测试连接'),
              ),
            ),
            if (_message != null) ...[
              const SizedBox(height: 8),
              Text(_message!, style: small),
            ],
            if (_error != null) ...[
              const SizedBox(height: 12),
              Notice(_error!),
            ],
            if (widget.service != null) ...[
              const SizedBox(height: 8),
              const Divider(),
              const SizedBox(height: 16),
              widget.service!(origin, ca?.pem),
            ],
          ],
        ),
      ),
      actions: [
        FilledButton(
          onPressed: () => Navigator.pop(context, _server.text),
          child: const Text('保存并关闭'),
        ),
      ],
    );
  }
}

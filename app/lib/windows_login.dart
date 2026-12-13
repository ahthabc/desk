import 'dart:async';

import 'package:material_ui/material_ui.dart';

import 'bridge.dart';
import 'design.dart';
import 'desk_session.dart';
import 'remote.dart';
import 'remote_view.dart';

bool _validEndpoint(String address) {
  final parts = address.split(':');
  final label = RegExp(r'^[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?$');
  if (parts.length > 2 ||
      parts.first.length > 253 ||
      !parts.first.split('.').every(label.hasMatch)) {
    return false;
  }
  if (parts.length == 1) return true;
  return RegExp(r'^[0-9]{1,5}$').hasMatch(parts.last) &&
      int.parse(parts.last) >= 1 &&
      int.parse(parts.last) <= 65535;
}

/// Standalone, authenticated RDP. The user chooses a trusted endpoint locally.
/// Neither the Desk API nor the device's advertised name supplies the address.
class WindowsLoginPage extends StatefulWidget {
  const WindowsLoginPage({
    super.key,
    required this.account,
    required this.device,
    required this.onExit,
    this.create = NativeRemote.windows,
  });
  final DeskSession account;
  final Device device;
  final VoidCallback onExit;
  final Remote Function(Map<String, dynamic>) create;
  @override
  State<WindowsLoginPage> createState() => _WindowsLoginPageState();
}

class _WindowsLoginPageState extends State<WindowsLoginPage> {
  final _host = TextEditingController();
  final _username = TextEditingController();
  final _password = TextEditingController();
  final _pin = TextEditingController();
  bool _busy = false, _graphical = false;
  String? _error;
  Remote? _remote;
  Timer? _poll;

  @override
  void dispose() {
    _poll?.cancel();
    for (final field in [_host, _username, _password, _pin]) {
      field.dispose();
    }
    super.dispose();
  }

  Future<bool> _authorized() async {
    try {
      final list = await widget.account.devices().timeout(
        const Duration(seconds: 8),
      );
      if (!mounted) return false;
      final local = widget.account.localDevice;
      return local?.id != widget.device.id &&
          local?.registering != true &&
          list.any(
            (d) =>
                d.id == widget.device.id &&
                d.os == 'Windows' &&
                d.online &&
                d.control,
          );
    } on DeskError {
      return false;
    } on TimeoutException {
      return false;
    }
  }

  void _form([String? error]) {
    _poll?.cancel();
    setState(() {
      _remote = null;
      _error = error;
    });
  }

  static const _denied = '无法确认设备在线和完全控制权限，请返回设备列表检查。';

  Future<void> _connect() async {
    if (_busy || _remote != null) return;
    final host = _host.text.trim();
    final pin = _pin.text.replaceAll(RegExp(r'[:\s]'), '');
    final user = _username.text.trim();
    if (!_validEndpoint(host)) {
      setState(() => _error = '请填写可信的主机名或 IPv4 地址，可附加端口号。');
      return;
    }
    if (pin.isNotEmpty && !RegExp(r'^[a-fA-F0-9]{64}$').hasMatch(pin)) {
      setState(() => _error = '请输入 64 位十六进制 SHA-256 指纹。');
      return;
    }
    if (!_graphical && (user.isEmpty || _password.text.isEmpty)) {
      setState(() => _error = '请输入 Windows 账号和密码。');
      return;
    }
    setState(() {
      _busy = true;
      _error = null;
    });
    final allowed = await _authorized();
    if (!mounted) return;
    _busy = false;
    if (!allowed) {
      _password.clear();
      _form(_denied);
      return;
    }
    final options = <String, dynamic>{
      'host': host,
      'pin': pin,
      'graphical': _graphical,
      if (!_graphical) ...{'username': user, 'password': _password.text},
    };
    _password.clear();
    final connection = widget.create(options);
    setState(() => _remote = connection);
    _poll = Timer.periodic(const Duration(seconds: 10), (timer) async {
      final allowed = await _authorized();
      if (mounted && timer.isActive && !allowed) _form(_denied);
    });
  }

  Widget _field(
    TextEditingController controller,
    String label, {
    String? hint,
    bool secret = false,
  }) => TextField(
    controller: controller,
    enabled: !_busy,
    obscureText: secret,
    autocorrect: false,
    enableSuggestions: false,
    enableIMEPersonalizedLearning: false,
    autofillHints: null,
    textInputAction: secret ? TextInputAction.done : TextInputAction.next,
    onSubmitted: secret ? (_) => _connect() : null,
    decoration: InputDecoration(labelText: label, hintText: hint),
  );

  @override
  Widget build(BuildContext context) {
    final remote = _remote;
    if (remote != null) {
      return RemoteView(
        key: ObjectKey(remote),
        device: widget.device,
        rdpHost: _host.text.trim(),
        origin: '',
        remote: remote,
        issue: (_, _) async => {'error': 'NOT_AUTHORIZED'},
        onExit: _form,
      );
    }
    return Scaffold(
      appBar: AppBar(
        leading: BackButton(onPressed: widget.onExit),
        title: const Text('登录 Windows'),
      ),
      body: Center(
        child: SingleChildScrollView(
          padding: const EdgeInsets.all(20),
          child: ConstrainedBox(
            constraints: const BoxConstraints(maxWidth: 460),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              mainAxisSize: MainAxisSize.min,
              children: [
                Text(
                  widget.device.name,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: Theme.of(context).textTheme.titleLarge,
                ),
                const SizedBox(height: 6),
                const Text(
                  '通过内网或 VPN 直连 RDP。若要恢复已断开的会话，请登录原 Windows 账号。请核对目标地址，账号和密码只用于登录该主机。',
                  style: TextStyle(color: muted),
                ),
                const SizedBox(height: 18),
                _field(_host, 'RDP 地址', hint: '主机名或 IPv4，可附加端口号'),
                const SizedBox(height: 14),
                SegmentedButton<bool>(
                  segments: const [
                    ButtonSegment(value: false, label: Text('账号登录 (NLA)')),
                    ButtonSegment(value: true, label: Text('Windows 登录画面')),
                  ],
                  showSelectedIcon: false,
                  selected: {_graphical},
                  onSelectionChanged: _busy
                      ? null
                      : (values) => setState(() {
                          _password.clear();
                          _graphical = values.single;
                          _error = null;
                        }),
                ),
                const SizedBox(height: 14),
                if (_graphical)
                  const Text(
                    '仅适用于已允许 TLS 图形登录的主机。连接后直接在 Windows 画面操作。若主机要求网络级身份验证，请选用账号登录。',
                    style: TextStyle(color: muted),
                  )
                else ...[
                  _field(_username, 'Windows 账号', hint: r'用户名或 域名\用户名'),
                  const SizedBox(height: 12),
                  _field(_password, 'Windows 密码', secret: true),
                ],
                const SizedBox(height: 12),
                _field(_pin, '证书 SHA-256 指纹（可选）'),
                const SizedBox(height: 6),
                const Text(
                  '默认验证主机名和系统信任链。自签名证书请填写通过可信渠道核实的指纹。',
                  style: TextStyle(fontSize: 13, color: muted),
                ),
                if (_error != null)
                  Padding(
                    padding: const EdgeInsets.only(top: 10),
                    child: Text(
                      _error!,
                      style: TextStyle(
                        color: Theme.of(context).colorScheme.error,
                      ),
                    ),
                  ),
                const SizedBox(height: 16),
                FilledButton(
                  onPressed: _busy ? null : _connect,
                  child: Text(_busy ? '正在核对权限…' : '连接 Windows'),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}

import 'dart:async';
import 'dart:io';
import 'dart:math' as math;

import 'package:flutter/foundation.dart' show Uint8List, visibleForTesting;
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';
import 'package:qr_flutter/qr_flutter.dart';

import 'design.dart';
import 'desk_session.dart';
import 'server_settings_dialog.dart';
import 'server_trust.dart';
import 'service_enrollment.dart';

class Login extends StatefulWidget {
  const Login({super.key, required this.account});
  final DeskSession account;
  @override
  State<Login> createState() => _LoginState();
}

/// The device service section of the settings, for a server and its CA.
/// Tests replace it so that no desk-agent is started.
@visibleForTesting
Widget Function(String? server, Uint8List? ca)? serviceSection;

/// What needs no account: the server and its private CA, and on Windows this
/// computer's system service. Gives back the address the dialog closed with.
/// The sign-in form and the settings page both open it.
Future<String?> showConnectionSettings(
  BuildContext context, {
  required DeskSession account,
  required String server,
}) => showDialog<String>(
  context: context,
  builder: (_) => ServerSettingsDialog(
    account: account,
    server: server,
    service: !Platform.isWindows
        ? null
        : serviceSection ??
              (server, ca) => ServiceEnrollment(
                server: server,
                ca: ca,
                // Enrolled or removed: the client looks again whether this
                // machine is served by the service.
                onChanged: account.localDevice?.refresh,
              ),
  ),
);

class _LoginState extends State<Login> {
  late final _server = TextEditingController(text: widget.account.origin);
  late final _user = TextEditingController(text: widget.account.username);
  final _password = TextEditingController(), _code = TextEditingController();
  String? _error, _caLabel;
  bool _busy = false, _hidden = true;

  @override
  void initState() {
    super.initState();
    _server.addListener(_showCa);
    _showCa();
  }

  /// A custom CA is a trust decision. Keep it visible, under the address it
  /// applies to, while the address is being edited.
  Future<void> _showCa() async {
    final String origin;
    try {
      origin = serverOrigin(_server.text);
    } on DeskError {
      if (_caLabel != null) setState(() => _caLabel = null);
      return;
    }
    ServerCa? ca;
    String label = '已信任自定义 CA 证书';
    try {
      ca = await ServerTrust(widget.account.trustKey).caFor(origin);
      final info = ca == null ? const <CaInfo>[] : describeCa(ca.pem);
      if (info.isNotEmpty) label = '已信任自定义 CA · ${info.first.short}';
    } catch (_) {
      // No controller library or unreadable storage: the label stays plain.
    }
    if (!mounted || origin != _originNow) return;
    setState(() => _caLabel = ca == null ? null : label);
  }

  String? get _originNow {
    try {
      return serverOrigin(_server.text);
    } on DeskError {
      return null;
    }
  }

  Future<void> _settings() async {
    final server = await showConnectionSettings(
      context,
      account: widget.account,
      server: _server.text,
    );
    if (!mounted) return;
    setState(() {
      _error = null;
      if (server != null) _server.text = server;
    });
    await _showCa();
  }

  @override
  void dispose() {
    _server.dispose();
    _user.dispose();
    _password.dispose();
    _code.dispose();
    super.dispose();
  }

  Future<void> _submit() async {
    if (_busy) return;
    setState(() {
      _busy = true;
      _error = null;
      widget.account.warning = null;
    });
    try {
      if (widget.account.challenge == null) {
        await widget.account.login(_server.text, _user.text, _password.text);
      } else {
        await widget.account.verify(_code.text);
      }
    } on DeskError catch (e) {
      _error = e.message;
    } finally {
      if (mounted) {
        setState(() {
          _busy = false;
          _password.clear();
          _hidden = true;
          _code.clear();
        });
      }
    }
  }

  List<Widget> _credentials() => [
    const FieldLabel('服务器地址'),
    TextField(
      controller: _server,
      enabled: !_busy,
      autocorrect: false,
      keyboardType: TextInputType.url,
      textInputAction: TextInputAction.next,
      decoration: const InputDecoration(
        prefixIcon: Icon(Icons.dns_outlined, size: 19),
        hintText: 'https://desk.example.com',
      ),
    ),
    if (_caLabel != null)
      Padding(
        padding: const EdgeInsets.only(top: 6),
        child: Row(
          children: [
            const Icon(Icons.shield_outlined, size: 15, color: ocean),
            const SizedBox(width: 6),
            Expanded(
              child: Text(
                _caLabel!,
                style: const TextStyle(fontSize: 12, color: muted),
              ),
            ),
            GestureDetector(
              onTap: _busy ? null : _settings,
              child: const Text(
                '更改',
                style: TextStyle(fontSize: 12, color: ocean),
              ),
            ),
          ],
        ),
      ),
    const SizedBox(height: 16),
    const FieldLabel('用户名'),
    TextField(
      controller: _user,
      enabled: !_busy,
      autocorrect: false,
      textInputAction: TextInputAction.next,
      decoration: const InputDecoration(
        prefixIcon: Icon(Icons.person_outline_rounded, size: 20),
        hintText: '输入账号名称',
      ),
    ),
    const SizedBox(height: 16),
    const FieldLabel('密码'),
    TextField(
      controller: _password,
      enabled: !_busy,
      obscureText: _hidden,
      autocorrect: false,
      enableSuggestions: false,
      onSubmitted: (_) => _submit(),
      decoration: InputDecoration(
        prefixIcon: const Icon(Icons.lock_outline_rounded, size: 19),
        hintText: '输入密码',
        suffixIcon: IconButton(
          tooltip: _hidden ? '显示密码' : '隐藏密码',
          onPressed: () => setState(() => _hidden = !_hidden),
          icon: Icon(
            _hidden ? Icons.visibility_outlined : Icons.visibility_off_outlined,
            size: 19,
          ),
        ),
      ),
    ),
  ];

  List<Widget> _verify(Challenge pending) => [
    if (pending.uri != null) ...[
      Center(
        child: QrImageView(
          data: pending.uri!,
          size: 156,
          backgroundColor: Colors.white,
          semanticsLabel: '使用身份验证器扫描此二维码',
        ),
      ),
      const SizedBox(height: 6),
      const Text('也可以手动输入密钥', style: TextStyle(color: muted, fontSize: 12)),
      SelectableText(
        pending.secret!,
        style: const TextStyle(
          fontSize: 13,
          fontWeight: FontWeight.w600,
          letterSpacing: .5,
        ),
      ),
      const SizedBox(height: 14),
    ],
    const FieldLabel('动态验证码'),
    TextField(
      controller: _code,
      autofocus: true,
      enabled: !_busy,
      keyboardType: TextInputType.number,
      inputFormatters: [
        FilteringTextInputFormatter.digitsOnly,
        LengthLimitingTextInputFormatter(6),
      ],
      onSubmitted: (_) => _submit(),
      decoration: const InputDecoration(
        hintText: '输入六位数字',
        prefixIcon: Icon(Icons.pin_outlined),
      ),
    ),
  ];

  Widget _form(bool compact) {
    final error = _error ?? widget.account.warning;
    final pending = widget.account.challenge;
    final setup = pending?.secret != null;
    return Center(
      child: SingleChildScrollView(
        padding: const EdgeInsets.symmetric(horizontal: 30, vertical: 20),
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 378),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            mainAxisSize: MainAxisSize.min,
            children: [
              if (compact && pending == null) ...[
                const Brand(dark: false),
                const SizedBox(height: 20),
              ],
              Text(
                pending == null
                    ? '登录远程桌面'
                    : setup
                    ? '绑定身份验证器'
                    : '两步验证',
                style: const TextStyle(
                  fontSize: 27,
                  fontWeight: FontWeight.w700,
                  letterSpacing: -.5,
                ),
              ),
              const SizedBox(height: 7),
              Text(
                pending == null
                    ? '登录后自动登记本机，默认关闭远程控制。'
                    : setup
                    ? '请在身份验证器中添加账号，并扫描下方二维码。'
                    : '请打开身份验证器，查看 ${widget.account.username} 的动态验证码。',
                style: const TextStyle(fontSize: 14, color: muted),
              ),
              SizedBox(height: setup ? 12 : 25),
              if (pending == null) ..._credentials() else ..._verify(pending),
              if (error != null) ...[const SizedBox(height: 12), Notice(error)],
              const SizedBox(height: 22),
              SizedBox(
                height: 48,
                child: FilledButton(
                  onPressed: _busy ? null : _submit,
                  child: _busy
                      ? const SizedBox.square(
                          dimension: 20,
                          child: CircularProgressIndicator(strokeWidth: 2),
                        )
                      : Text(
                          pending == null
                              ? '登录'
                              : setup
                              ? '绑定并登录'
                              : '验证并登录',
                          style: const TextStyle(fontSize: 16),
                        ),
                ),
              ),
              if (pending != null)
                TextButton(
                  onPressed: _busy
                      ? null
                      : () => setState(() {
                          widget.account.challenge = null;
                          _code.clear();
                          _error = null;
                        }),
                  child: const Text('返回登录'),
                ),
              // The server's address and the CA it is trusted by are set before
              // any account signs in, so this is reachable from the empty form.
              if (pending == null)
                TextButton.icon(
                  onPressed: _busy ? null : _settings,
                  icon: const Icon(Icons.tune_rounded, size: 18),
                  label: const Text('连接设置'),
                ),
            ],
          ),
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) => Scaffold(
    backgroundColor: Colors.white,
    body: LayoutBuilder(
      builder: (context, size) {
        final compact = size.maxWidth < 744 || size.maxHeight < 480;
        if (compact) return _form(true);
        return Row(
          children: [
            Expanded(
              flex: 9,
              child: Container(
                decoration: const BoxDecoration(
                  gradient: LinearGradient(
                    colors: [
                      Color(0xff102442),
                      Color(0xff123247),
                      Color(0xff10585c),
                    ],
                    begin: Alignment.topLeft,
                    end: Alignment.bottomRight,
                  ),
                ),
                padding: const EdgeInsets.all(36),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    const Brand(),
                    Expanded(
                      child: Center(
                        child: AspectRatio(
                          aspectRatio: 1.22,
                          child: CustomPaint(painter: _LinkArt()),
                        ),
                      ),
                    ),
                    const Row(
                      children: [
                        Icon(Icons.shield_outlined, color: mint, size: 18),
                        SizedBox(width: 9),
                        Text(
                          '远程会话采用端到端加密',
                          style: TextStyle(
                            color: Color(0xffd2efef),
                            fontSize: 13,
                          ),
                        ),
                      ],
                    ),
                  ],
                ),
              ),
            ),
            Expanded(flex: 11, child: _form(false)),
          ],
        );
      },
    ),
  );
}

/// A pair of desk displays, drawn in app colors at the available resolution.
class _LinkArt extends CustomPainter {
  @override
  void paint(Canvas canvas, Size size) {
    canvas.scale(size.width / 440);
    final pen = Paint();
    for (int x = 10; x < 440; x += 20) {
      for (int y = 10; y < 360; y += 20) {
        canvas.drawCircle(
          Offset(x.toDouble(), y.toDouble()),
          1,
          pen..color = const Color(0x3364c4dc),
        );
      }
    }
    for (int i = 0; i < 3; i++) {
      canvas.drawOval(
        Rect.fromCenter(
          center: const Offset(220, 180),
          width: 390.0 - 30 * i,
          height: 240.0 - 20 * i,
        ),
        pen
          ..style = PaintingStyle.stroke
          ..strokeWidth = 1
          ..color = const Color(0x3323dda9),
      );
    }
    pen.style = PaintingStyle.fill;
    void display(
      double x,
      double y,
      double scale,
      Color glow,
      Color sky,
      Color hill,
    ) {
      canvas.save();
      canvas.translate(x, y);
      canvas.scale(scale);
      canvas.drawRRect(
        RRect.fromRectAndRadius(
          const Rect.fromLTWH(80, 120, 30, 30),
          const Radius.circular(4),
        ),
        pen..color = glow,
      );
      canvas.drawRRect(
        RRect.fromRectAndRadius(
          const Rect.fromLTWH(50, 147, 90, 5),
          const Radius.circular(3),
        ),
        pen,
      );
      final rect = RRect.fromRectAndRadius(
        const Rect.fromLTWH(0, 0, 190, 126),
        const Radius.circular(13),
      );
      canvas.drawRRect(rect, pen);
      final screen = rect.deflate(5);
      canvas.clipRRect(screen);
      canvas.drawRRect(screen, pen..color = sky);
      canvas.drawCircle(const Offset(138, 40), 17, pen..color = glow);
      for (int i = 0; i < 3; i++) {
        final path = Path()..moveTo(0, 126);
        for (double j = 0; j <= 190; j += 2) {
          path.lineTo(j, 72 + i * 19 + math.sin(j / 30 + i) * 18);
        }
        path.lineTo(190, 126);
        canvas.drawPath(path, pen..color = Color.lerp(hill, ink, i * .34)!);
      }
      canvas.restore();
    }

    display(
      38,
      52,
      .94,
      const Color(0xffa5dfff),
      const Color(0xff508ad1),
      const Color(0xff3063ae),
    );
    display(
      201,
      151,
      1.07,
      mint,
      const Color(0xff2bafa4),
      const Color(0xff04756f),
    );
    canvas.drawCircle(const Offset(220, 164), 30, pen..color = ink);
    canvas.drawCircle(const Offset(220, 164), 25, pen..color = Colors.white);
    final arrows = Path()
      ..moveTo(207, 158)
      ..lineTo(231, 158)
      ..lineTo(224, 151)
      ..moveTo(233, 170)
      ..lineTo(209, 170)
      ..lineTo(216, 177);
    canvas.drawPath(
      arrows,
      pen
        ..style = PaintingStyle.stroke
        ..color = ocean
        ..strokeWidth = 3
        ..strokeJoin = StrokeJoin.round
        ..strokeCap = StrokeCap.round,
    );
  }

  @override
  bool shouldRepaint(_LinkArt oldDelegate) => false;
}

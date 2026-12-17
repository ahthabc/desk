import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:material_ui/material_ui.dart';

import 'design.dart';

/// Runs desk-agent beside the app. A private CA goes into a file of its own for
/// the call, because the elevated child cannot read the app's storage.
Future<ProcessResult> _runAgent(List<String> args, Uint8List? ca) async {
  Directory? dir;
  if (ca != null) {
    dir = await Directory.systemTemp.createTemp('desk-ca-');
    await File('${dir.path}\\ca.pem').writeAsBytes(ca, flush: true);
    args = [...args, '--ca', '${dir.path}\\ca.pem'];
  }
  try {
    return await Process.run(
      '${File(Platform.resolvedExecutable).parent.path}\\desk-agent.exe',
      args,
      stdoutEncoding: utf8,
      stderrEncoding: utf8,
    );
  } finally {
    await dir?.delete(recursive: true);
  }
}

enum _Service { unknown, absent, stopped, running }

/// This machine's Desk system service: enrollment, status and removal, started
/// from the settings instead of an administrator's terminal.
///
/// Every action goes through desk-agent. Windows asks the administrator for
/// consent, and the window that follows shows that administrator the server
/// and the CA to confirm; only the service query runs without any prompt.
class ServiceEnrollment extends StatefulWidget {
  const ServiceEnrollment({
    super.key,
    required this.server,
    required this.ca,
    this.invoke = _runAgent,
    this.onChanged,
  });

  /// The server to enroll to. Null while the address is not an HTTPS origin.
  /// It reaches the elevated process as one argument, quotes excluded by the
  /// origin's own validation.
  final String? server;

  /// The PEM of the private CA chosen for that server, if any.
  final Uint8List? ca;
  final Future<ProcessResult> Function(List<String> args, Uint8List? ca) invoke;

  /// After the service was enrolled or removed: the client of a machine whose
  /// service is enrolled registers no device of its own.
  final VoidCallback? onChanged;

  @override
  State<ServiceEnrollment> createState() => _ServiceEnrollmentState();
}

class _ServiceEnrollmentState extends State<ServiceEnrollment> {
  _Service _service = _Service.unknown;
  bool _busy = false;
  String? _notice;

  @override
  void initState() {
    super.initState();
    _query();
  }

  Future<void> _query() async {
    _Service service = _Service.unknown;
    try {
      final result = await widget.invoke(['service-status'], null);
      // desk-agent's own error text names the service, so only its answer counts.
      // The last field is newer than the service it describes: absent in older
      // programs, which never say whether the service is enrolled.
      final status = RegExp(
        r'^installed=([01]) running=([01])(?: enrolled=([01]))?$',
        multiLine: true,
      ).firstMatch('${result.stdout}');
      if (result.exitCode == 0 && status != null) {
        service = switch ((status[1], status[2])) {
          ('0', _) => _Service.absent,
          (_, '1') => _Service.running,
          _ => _Service.stopped,
        };
      }
    } catch (_) {
      // No desk-agent beside the app: unknown.
    }
    if (mounted) setState(() => _service = service);
  }

  static String _failure(ProcessResult result) {
    final text = '${result.stderr}'.trim().replaceFirst(
      RegExp(r'^Error:\s*'),
      '',
    );
    return text.isEmpty ? '操作未完成，请看弹出的管理员窗口。' : text;
  }

  Future<void> _act(
    String verb, {
    required String title,
    required String question,
    required String done,
  }) async {
    final server = widget.server;
    if (_busy || server == null) return;
    final ok = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: Text(title),
        content: Text(question),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context, false),
            child: const Text('取消'),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(context, true),
            child: Text(title),
          ),
        ],
      ),
    );
    if (ok != true || !mounted || _busy) return;
    setState(() {
      _busy = true;
      _notice = null;
    });
    try {
      // Only enrollment takes a server and its CA; the other two take nothing.
      final result = await widget.invoke([
        verb,
        '--gui',
        if (verb == 'enroll') ...['--server', server],
      ], verb == 'enroll' ? widget.ca : null);
      if (mounted) {
        setState(() {
          _notice = result.exitCode == 0 ? done : _failure(result);
        });
      }
      if (result.exitCode == 0) widget.onChanged?.call();
    } catch (_) {
      if (mounted) setState(() => _notice = '无法运行 desk-agent，请检查 Desk 安装。');
    } finally {
      if (mounted) {
        setState(() => _busy = false);
        await _query();
      }
    }
  }

  String get _description => switch (_service) {
    _Service.running =>
      '系统服务运行中。入网后本机在后台连接服务器，无需有人登录；每次操作都会先经过 Windows 的管理员确认。',
    _Service.stopped => '系统服务已安装，当前没有运行。',
    _Service.absent =>
      '本机没有安装 Desk 系统服务。便携版只能在本机有人登录时充当被控端；要在登录界面和锁屏上被远程操作，请用安装包安装后入网。',
    _Service.unknown => '无法读取系统服务状态，请检查 Desk 安装。',
  };

  @override
  Widget build(BuildContext context) {
    final installed = switch (_service) {
      _Service.running || _Service.stopped => true,
      _ => false,
    };
    final server = widget.server;
    // Enrollment is an administrator's decision; a new server needs a new one.
    final ready = installed && !_busy && server != null;
    final small = const TextStyle(fontSize: 13, color: muted);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        const FieldLabel('本机设备服务'),
        Text(_description, style: small),
        if (installed && server == null) ...[
          const SizedBox(height: 6),
          Text('请先填写正确的 HTTPS 服务器地址。', style: small),
        ],
        if (installed) ...[
          const SizedBox(height: 12),
          Wrap(
            spacing: 8,
            runSpacing: 8,
            children: [
              FilledButton(
                onPressed: ready
                    ? () => _act(
                        'enroll',
                        title: '入网',
                        question:
                            'Windows 将请求管理员确认，随后在弹出的窗口里列出服务器和 CA 证书，需要管理员再次确认。'
                            '设备先等待后台审批；需要入网令牌时请改用命令行 desk-agent enroll。',
                        done: '入网请求已完成。设备编号和审批状态显示在弹出的管理员窗口里，审批通过后本机自动上线。',
                      )
                    : null,
                child: Text(_service == _Service.running ? '重新入网' : '入网'),
              ),
              OutlinedButton(
                onPressed: ready
                    ? () => _act(
                        'status',
                        title: '查看状态',
                        question: 'Windows 将请求管理员确认，状态显示在弹出的窗口里。',
                        done: '设备服务状态显示在弹出的管理员窗口里。',
                      )
                    : null,
                child: const Text('查看状态'),
              ),
              OutlinedButton(
                onPressed: ready
                    ? () => _act(
                        'unenroll',
                        title: '退网',
                        question: 'Windows 将请求管理员确认。退网后本机不再连接服务器，后台的设备记录保留。',
                        done: '本机已退网。',
                      )
                    : null,
                child: const Text('退网'),
              ),
            ],
          ),
        ],
        if (_notice != null) ...[const SizedBox(height: 10), Notice(_notice!)],
      ],
    );
  }
}

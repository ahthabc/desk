import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'design.dart';

// The packaged desktop entry always opens the visible client. Never generate an
// Exec line from a user-provided path or overwrite a desktop's own preferences.
class LinuxLoginItem {
  LinuxLoginItem(String config, this.desktop)
    : link = Link('$config/autostart/desk-app.desktop');

  final Link link;
  final String desktop;

  Future<String> invoke(String method) async {
    final type = await FileSystemEntity.type(link.path, followLinks: false);
    if (type == FileSystemEntityType.notFound) {
      if (!await File(desktop).exists()) return 'notInstalled';
      if (method == 'enable') {
        await link.parent.create(recursive: true);
        await link.create(desktop);
        return 'enabled';
      }
      return 'disabled';
    }
    if (type != FileSystemEntityType.link || await link.target() != desktop) {
      return 'conflict';
    }
    if (method == 'disable') {
      await link.delete();
      return 'disabled';
    }
    return 'enabled';
  }
}

Future<String> _invoke(String method) async {
  if (defaultTargetPlatform == TargetPlatform.linux) {
    final env = Platform.environment;
    final config = env['XDG_CONFIG_HOME'] ?? '';
    final home = env['HOME'] ?? '';
    if (Platform.resolvedExecutable != '/usr/lib/desk/desk-app' ||
        (!config.startsWith('/') && !home.startsWith('/'))) {
      return 'notInstalled';
    }
    return LinuxLoginItem(
      config.startsWith('/') ? config : '$home/.config',
      '/usr/share/applications/desk-app.desktop',
    ).invoke(method);
  }
  const channel = MethodChannel('desk/login-startup');
  return await channel.invokeMethod<String>(method) ?? 'unavailable';
}

class LoginStartupSetting extends StatefulWidget {
  const LoginStartupSetting({super.key, this.enabled = true});
  final bool enabled;

  @override
  State<LoginStartupSetting> createState() => _LoginStartupSettingState();
}

class _LoginStartupSettingState extends State<LoginStartupSetting> {
  late final AppLifecycleListener _listener;
  String _status = 'loading';
  bool _busy = false;
  bool _failed = false;

  @override
  void initState() {
    super.initState();
    _listener = AppLifecycleListener(onResume: _refresh);
    _refresh();
  }

  @override
  void dispose() {
    _listener.dispose();
    super.dispose();
  }

  void _refresh() => _run('status');

  Future<void> _run(String method) async {
    if (_busy || (method != 'status' && !widget.enabled)) return;
    setState(() {
      _busy = true;
      _failed = false;
    });
    String state;
    var failed = false;
    try {
      state = await _invoke(method);
    } on Exception {
      state = 'unavailable';
      if (method != 'status') {
        failed = true;
        try {
          state = await _invoke('status');
        } on Exception {
          // Do not claim that the last reported state is still current.
        }
      }
    }
    if (!mounted) return;
    setState(() {
      _busy = false;
      _failed = failed;
      _status = state;
    });
  }

  @override
  Widget build(BuildContext context) {
    final canChange = widget.enabled && !_busy;
    final known = _status == 'enabled' || _status == 'disabled';
    final hint = switch (_status) {
      'loading' => '正在读取登录项…',
      'pending' => '等待系统批准。请在系统设置的「登录项与扩展」中允许 Desk。',
      'conflict' => '已存在其他同名启动项，请先在系统中核对。',
      'notInstalled' => '请使用安装包安装 Desk 后设置登录启动。',
      'enabled' || 'disabled' => switch (defaultTargetPlatform) {
        TargetPlatform.windows =>
          '登录后启动到系统托盘。点关闭按钮可收起窗口，右键托盘图标可退出 Desk。请在系统的启动应用中允许 Desk。',
        TargetPlatform.macOS => '登录后在菜单栏启动。点红色关闭按钮可隐藏窗口，选择菜单栏中的「退出 Desk」可停止运行。',
        _ => '仅在当前用户登录系统后打开客户端。远控权限由本机模式决定。',
      },
      _ => '无法读取启动项，请在系统设置中检查。',
    };
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Row(
          children: [
            const Expanded(
              child: Text(
                '登录系统后自动启动 Desk',
                style: TextStyle(fontWeight: FontWeight.w600),
              ),
            ),
            Switch(
              value: _status == 'enabled',
              onChanged: known && canChange
                  ? (on) => _run(on ? 'enable' : 'disable')
                  : null,
            ),
          ],
        ),
        Text(hint, style: const TextStyle(fontSize: 13, color: muted)),
        if (_failed)
          const Text(
            '无法更改启动项，请检查系统设置。',
            style: TextStyle(fontSize: 13, color: Color(0xff894018)),
          ),
        if (_status == 'pending')
          Wrap(
            children: [
              TextButton(
                onPressed: canChange ? () => _run('openSettings') : null,
                child: const Text('打开登录项'),
              ),
              TextButton(
                onPressed: canChange ? () => _run('disable') : null,
                child: const Text('取消申请'),
              ),
            ],
          ),
      ],
    );
  }
}

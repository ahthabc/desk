import 'dart:async';

import 'package:material_ui/material_ui.dart';

import 'design.dart';
import 'desk_session.dart';

typedef DesktopSelection = (Device, WindowsDesktop?, {bool login});

/// A new session always starts from the device and permission just displayed.
/// Polling never issues a ticket or acts on a previous user's selection.
class WindowsDesktopDialog extends StatefulWidget {
  const WindowsDesktopDialog({
    super.key,
    required this.account,
    required this.device,
    required this.requireTarget,
  });
  final DeskSession account;
  final Device device;
  final bool requireTarget;

  @override
  State<WindowsDesktopDialog> createState() => _WindowsDesktopDialogState();
}

class _WindowsDesktopDialogState extends State<WindowsDesktopDialog> {
  late Device _device = widget.device;
  Timer? _poll;
  String? _error;
  bool _loading = false;

  @override
  void initState() {
    super.initState();
    if (_device.waitingForWindows) unawaited(_refresh());
    _poll = Timer.periodic(const Duration(seconds: 3), (_) => _refresh());
  }

  @override
  void dispose() {
    _poll?.cancel();
    super.dispose();
  }

  Future<void> _refresh() async {
    if (_loading) return;
    _loading = true;
    try {
      final list = await widget.account.devices();
      if (!mounted) return;
      final next = list
          .where((d) => d.id == widget.device.id && d.os == 'Windows')
          .firstOrNull;
      setState(() {
        _error = next == null
            ? '设备已移除或访问权限已变更'
            : !next.online
            ? '设备已离线'
            : null;
        if (next != null) _device = next;
      });
    } on DeskError catch (e) {
      if (mounted) setState(() => _error = e.message);
    } finally {
      _loading = false;
    }
  }

  @override
  Widget build(BuildContext context) {
    final choices = _device.desktops;
    final unknown =
        !widget.requireTarget &&
        choices.isEmpty &&
        _device.windowsDesktopState == null;
    final waiting =
        _error == null &&
        (unknown ||
            _device.waitingForWindows ||
            (widget.requireTarget && choices.isEmpty));
    // Older servers may report locks per desktop without a summary.
    final waitReason = waiting && choices.isNotEmpty
        ? 'locked'
        : _device.windowsDesktopState;
    return AlertDialog(
      scrollable: true,
      title: Text(waiting ? '等待 Windows 桌面' : '选择 Windows 桌面'),
      content: SizedBox(
        width: 380,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(
              '${_device.name} · ${_device.permission}',
              style: const TextStyle(color: muted),
              maxLines: 2,
              overflow: TextOverflow.ellipsis,
            ),
            const SizedBox(height: 10),
            if (_error != null)
              Text(_error!)
            else ...[
              if (waiting) ...[
                Text(
                  unknown
                      ? '服务器未报告桌面状态。如 RDP 已断开，请先重新登录 Windows。'
                      : switch (waitReason) {
                          'locked' => 'Windows 已锁定。请在被控电脑上解锁，然后选择桌面。',
                          'unavailable' => '桌面暂不可用，请检查锁屏或显示器状态。',
                          'inactive' => '设备在线，Desk 未检测到活动桌面。请在被控电脑上登录或解锁 Windows。若 RDP 已断开，请重新连接并保持会话。',
                          _ => '尚未收到可供选择的桌面列表，请等待设备更新。',
                        },
                ),
                const SizedBox(height: 8),
                const Text(
                  '此窗口每 3 秒刷新一次。桌面恢复后可直接选择。',
                  style: TextStyle(color: muted, fontSize: 13),
                ),
              ],
              if (_device.control)
                TextButton.icon(
                  onPressed: () => Navigator.pop<DesktopSelection>(context, (
                    _device,
                    null,
                    login: true,
                  )),
                  icon: const Icon(Icons.login, size: 18),
                  label: const Text('使用独立 RDP 登录'),
                ),
              if ((!waiting || unknown) && choices.isEmpty)
                FilledButton(
                  onPressed: () => Navigator.pop<DesktopSelection>(context, (
                    _device,
                    null,
                    login: false,
                  )),
                  child: Text(unknown ? '登录后重试' : '连接此桌面'),
                ),
              for (final choice in choices)
                ListTile(
                  key: ValueKey(choice.id),
                  contentPadding: EdgeInsets.zero,
                  enabled: !choice.locked,
                  leading: Icon(
                    choice.locked
                        ? Icons.lock_outline
                        : choice.logonScreen
                        ? Icons.login
                        : Icons.desktop_windows_outlined,
                  ),
                  title: Text(choice.label),
                  trailing: choice.locked
                      ? const Text('已锁屏')
                      : const Icon(Icons.chevron_right),
                  onTap: choice.locked
                      ? null
                      : () => Navigator.pop<DesktopSelection>(context, (
                          _device,
                          choice,
                          login: false,
                        )),
                ),
            ],
          ],
        ),
      ),
      actions: [
        TextButton(onPressed: _refresh, child: const Text('刷新')),
        TextButton(
          onPressed: () => Navigator.pop(context),
          child: const Text('取消'),
        ),
      ],
    );
  }
}

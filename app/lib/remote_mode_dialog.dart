import 'package:flutter/foundation.dart';
import 'package:material_ui/material_ui.dart';

import 'design.dart';
import 'desk_session.dart';

enum RemoteMode {
  off('禁止远控'),
  assistance('远程协助'),
  unattended('无人值守');

  const RemoteMode(this.label);
  final String label;

  static RemoteMode of(LocalDevice device) {
    if (device.unattended) return unattended;
    return device.allowed ? assistance : off;
  }
}

class RemoteModeDialog extends StatefulWidget {
  const RemoteModeDialog({super.key, required this.device});
  final LocalDevice device;

  @override
  State<RemoteModeDialog> createState() => _RemoteModeDialogState();
}

class _RemoteModeDialogState extends State<RemoteModeDialog> {
  late RemoteMode _mode = RemoteMode.of(widget.device);

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: widget.device,
    builder: (context, _) {
      final device = widget.device;
      final user = device.connectedUsername;
      if (user != null) {
        return AlertDialog(
          title: const Text('本机正在接受远程连接'),
          content: Text('$user 已连接。请先断开连接再修改模式。'),
          actions: [
            TextButton(
              onPressed: () => Navigator.pop(context),
              child: const Text('取消'),
            ),
            FilledButton(
              onPressed: device.canToggle
                  ? () {
                      device.allow(false);
                      Navigator.pop(context);
                    }
                  : null,
              child: const Text('断开并关闭远控'),
            ),
          ],
        );
      }
      final ready = device.online && device.state == 'active';
      final unattended = _mode == RemoteMode.unattended;
      final canSave =
          device.canToggle &&
          (!unattended || ready) &&
          RemoteMode.of(device) != _mode;
      return AlertDialog(
        scrollable: true,
        insetPadding: const EdgeInsets.all(16),
        title: const Text('本机远控模式'),
        content: SizedBox(
          width: 460,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Wrap(
                spacing: 8,
                children: [
                  for (final mode in RemoteMode.values)
                    ChoiceChip(
                      label: Text(mode.label),
                      selected: mode == _mode,
                      onSelected: (selected) {
                        if (!selected) return;
                        setState(() => _mode = mode);
                      },
                    ),
                ],
              ),
              const SizedBox(height: 14),
              if (defaultTargetPlatform == TargetPlatform.windows &&
                  _mode != RemoteMode.off)
                const Text(
                  '完全控制会话结束时，Desk 会请求 Windows 锁定本机。仅查看不会触发锁屏。',
                  style: TextStyle(color: muted, fontSize: 13),
                ),
              if (!unattended)
                Text(
                  _mode == RemoteMode.off
                      ? '禁止远程连接并停用无人值守。本机仍保持在线。'
                      : '每次连接都需要在本机确认。重启客户端后关闭远控。',
                )
              else if (!ready)
                const Notice('本机通过管理员审批并上线后，才能设置无人值守。')
              else ...[
                const Notice(
                  '后台已授权和今后新增授权的账号都能直接连接，无需本机再次确认。每个账号按后台权限仅查看或完全控制本机。',
                ),
                const SizedBox(height: 12),
                const Text('重启客户端后自动恢复。锁屏时无法查看或控制桌面。关闭「允许远程控制」即可断开连接并停用无人值守。'),
              ],
            ],
          ),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context),
            child: const Text('取消'),
          ),
          FilledButton(
            onPressed: canSave
                ? () {
                    if (unattended) {
                      device.setUnattended();
                    } else {
                      device.allow(_mode == RemoteMode.assistance);
                    }
                    Navigator.pop(context);
                  }
                : null,
            child: Text(unattended && !device.unattended ? '确认开启无人值守' : '保存'),
          ),
        ],
      );
    },
  );
}

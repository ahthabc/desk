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
    if (device.served) return assistance;
    return device.allowed ? assistance : off;
  }

  static String labelOf(LocalDevice device) => !device.served
      ? of(device).label
      : switch (device.serviceMode) {
          ServiceMode.assistance => assistance.label,
          ServiceMode.unattended => unattended.label,
          ServiceMode.limited => '无人值守（限原账号接续）',
          ServiceMode.other => '其他 Windows 用户已设置',
          null => '待核实',
        };
}

class RemoteModeDialog extends StatefulWidget {
  const RemoteModeDialog({super.key, required this.device});
  final LocalDevice device;

  @override
  State<RemoteModeDialog> createState() => _RemoteModeDialogState();
}

class _RemoteModeDialogState extends State<RemoteModeDialog> {
  late final _service = widget.device.served;
  late final _original = widget.device.serviceMode;
  late RemoteMode? _selection = _original == ServiceMode.limited
      ? null
      : RemoteMode.of(widget.device);

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: widget.device,
    builder: (context, _) {
      final device = widget.device;
      if (_service != device.served || _original != device.serviceMode) {
        return AlertDialog(
          title: const Text('本机远控模式已变化'),
          content: const Text('请重新打开设置并核对当前模式。'),
          actions: [
            TextButton(
              onPressed: () => Navigator.pop(context),
              child: const Text('关闭'),
            ),
          ],
        );
      }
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
      final ready = _service || (device.online && device.state == 'active');
      final unattended = _selection == RemoteMode.unattended;
      final limited = _original == ServiceMode.limited;
      final canSave =
          device.canToggle &&
          _selection != null &&
          (!unattended || ready) &&
          (limited || RemoteMode.of(device) != _selection);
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
                    if (!_service || mode != RemoteMode.off)
                      ChoiceChip(
                        label: Text(mode.label),
                        selected: mode == _selection,
                        onSelected: (selected) {
                          if (!selected) return;
                          setState(() => _selection = mode);
                        },
                      ),
                ],
              ),
              const SizedBox(height: 14),
              if (defaultTargetPlatform == TargetPlatform.windows &&
                  _selection != RemoteMode.off)
                const Text(
                  '完全控制会话结束时，Desk 会请求 Windows 锁定本机。仅查看不会触发锁屏。',
                  style: TextStyle(color: muted, fontSize: 13),
                ),
              if (_service) ...[
                if (limited)
                  const Notice('当前仅允许原指定账号在登录后自动接续。选择远程协助可撤销，开启无人值守将替换原范围。'),
                if (unattended) ...[
                  const Notice(
                    '后台授予完全控制和安全桌面权限的账号（含今后新增的账号）可直接控制当前 Windows 用户的本地控制台，登录换号后可自动接续，无需本机再次确认。',
                  ),
                  const SizedBox(height: 12),
                  const Text('请先结束当前远程连接。此设置由系统服务保存，退网后清除，不适用于 RDP 桌面。'),
                ] else if (_selection == RemoteMode.assistance)
                  const Text('关闭此用户的无人值守。新的用户桌面连接需要本机确认，系统服务和后台安全桌面权限保持不变。'),
              ] else if (!unattended)
                Text(
                  _selection == RemoteMode.off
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
                    if (_service) {
                      device.setServiceUnattended(unattended);
                    } else if (unattended) {
                      device.setUnattended();
                    } else {
                      device.allow(_selection == RemoteMode.assistance);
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

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'design.dart';
import 'desk_session.dart';
import 'remote_mode_dialog.dart';

class LocalDeviceCard extends StatelessWidget {
  const LocalDeviceCard({
    super.key,
    required this.device,
    required this.onRetry,
  });

  final LocalDevice device;
  final VoidCallback onRetry;

  String get _description {
    if (device.error != null) return device.error!;
    if (device.modeError != null) return device.modeError!;
    if (device.changing) return '正在更新远控模式…';
    switch (device.state) {
      case '':
        return '正在登记本机…';
      case 'pending':
        if (device.unattended) return '等待管理员审批。通过审批前无法连接本机。';
        if (!device.online) return '尚未连上服务器，请检查网络。管理员审批通过后，每次连接仍需本机确认。';
        return '等待管理员审批。审批通过后，每次连接仍需在本机确认。';
      case 'disabled':
        return '管理员已禁用本机，请联系管理员重新启用。';
      case 'deleted':
        return '本机已被移除，请联系管理员。';
      case 'active':
        if (!device.online) return '正在重新连接服务器，暂时无法接收远程连接。';
        if (!device.allowed) return '开启后，仅已获授权的用户可请求连接，每次连接都需在本机确认。';
        switch (device.windowsSession) {
          case 'disconnected':
            return 'Windows 会话已断开。重新登录该会话后可再次连接。';
          case 'locked':
            return 'Windows 桌面已锁定，解锁后可继续。';
          case 'inactive':
            return '当前 Windows 会话未激活或不受支持。';
          case 'unknown':
            return '无法读取 Windows 会话状态，正在自动重试。';
        }
        return switch (device.worker) {
          'ready' when device.unattended =>
            '后台授权的账号无需本机确认即可连接。重启后自动恢复，关闭开关可停用。',
          'ready' => '每次连接都需在本机确认。关闭开关会断开当前远程连接。',
          'starting' => '正在检测本机桌面…',
          'display_pending' => '暂时无法读取主显示器尺寸，正在自动重试。请检查显示器连接和显示设置。',
          'offline' || 'REASON_NO_ACTIVE_SESSION' => '正在等待本地桌面，请确认当前用户已在本机登录。',
          'REASON_PERMISSION_NOT_GRANTED' when device.showMacPermissions =>
            '点击上方未授权的项目，在系统设置中打开权限。如已开启，请重启客户端。',
          'REASON_PERMISSION_NOT_GRANTED' =>
            '请在「系统设置 → 隐私与安全性」中补齐权限。如已开启，请重启客户端。',
          'REASON_UNSUPPORTED_ENVIRONMENT' => '当前桌面环境不支持远程控制。',
          _ => '桌面暂不可用，请检查锁屏状态和系统权限。',
        };
      default:
        return '本机暂时无法接受远程连接，请检查服务器状态。';
    }
  }

  static const _settings = OptionalMethodChannel('desk/permissions');

  Widget _permission(String label, bool? granted, String pane) {
    final (text, color) = switch (granted) {
      true => ('已授权', ocean),
      false => ('未授权', const Color(0xff894018)),
      null => ('未检测', muted),
    };
    final chip = DecoratedBox(
      decoration: BoxDecoration(
        color: color.withValues(alpha: 0.08),
        borderRadius: BorderRadius.circular(6),
      ),
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 9, vertical: 4),
        child: Text(
          '$label · $text',
          style: TextStyle(
            color: color,
            fontSize: 12,
            fontWeight: FontWeight.w500,
          ),
        ),
      ),
    );
    if (granted != false) return chip;
    // Only the user can grant it. Take them to the exact pane.
    return Tooltip(
      message: '打开系统设置中的「$label」',
      child: MouseRegion(
        cursor: SystemMouseCursors.click,
        child: GestureDetector(
          onTap: () => _settings.invokeMethod<void>('open', pane).ignore(),
          child: chip,
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) =>
      device.served ? _served(context) : _registered(context);

  Widget _modeButton(BuildContext context) => Tooltip(
    message: '设置远控模式',
    child: TextButton.icon(
      onPressed: device.canToggle && device.connectedUsername == null
          ? () => showDialog<void>(
              context: context,
              builder: (_) => RemoteModeDialog(device: device),
            )
          : null,
      style: TextButton.styleFrom(
        padding: const EdgeInsets.symmetric(horizontal: 6),
        visualDensity: VisualDensity.compact,
      ),
      icon: const Icon(Icons.tune_rounded, size: 17),
      label: Text('模式 · ${RemoteMode.labelOf(device)}'),
    ),
  );

  /// The enrolled service owns its mode independently of client registration.
  Widget _served(BuildContext context) => Container(
    padding: const EdgeInsets.symmetric(vertical: 14, horizontal: 18),
    decoration: BoxDecoration(
      color: Colors.white,
      borderRadius: BorderRadius.circular(14),
      border: Border.all(color: ocean),
    ),
    child: Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Row(
          children: [
            const Icon(Icons.computer_rounded, size: 20, color: ocean),
            const SizedBox(width: 8),
            const Text('本机', style: TextStyle(fontWeight: FontWeight.w700)),
            const SizedBox(width: 8),
            Flexible(
              child: Text(
                device.name,
                overflow: TextOverflow.ellipsis,
                style: const TextStyle(fontWeight: FontWeight.w500),
              ),
            ),
            const SizedBox(width: 12),
            const Icon(Icons.circle, size: 8, color: Color(0xff149775)),
            const SizedBox(width: 5),
            const Text('由系统服务提供', style: TextStyle(fontSize: 13, color: ocean)),
          ],
        ),
        Wrap(
          crossAxisAlignment: WrapCrossAlignment.center,
          children: [
            _modeButton(context),
            IconButton(
              tooltip: '刷新远控模式',
              onPressed: device.changing ? null : device.refreshServiceMode,
              visualDensity: VisualDensity.compact,
              icon: const Icon(Icons.refresh, size: 17),
            ),
          ],
        ),
        Text(
          device.modeError ??
              (device.changing
                  ? '正在核对系统服务设置…'
                  : switch (device.serviceMode) {
                      ServiceMode.unattended =>
                        '后台授予完全控制和安全桌面权限的账号可在当前 Windows 用户登录后自动进入本地控制台。',
                      ServiceMode.limited => '仅原指定账号可在登录换号后自动接续。点击模式可更改或撤销。',
                      ServiceMode.other => '无人值守绑定到另一位 Windows 用户，请使用原用户登录后管理。',
                      ServiceMode.assistance =>
                        '新的用户桌面连接需要本机确认。锁屏和登录界面访问由后台授权。',
                      null => '系统服务已入网，客户端无需保持运行。',
                    }),
          style: TextStyle(fontSize: 13, color: muted),
        ),
      ],
    ),
  );

  Widget _registered(BuildContext context) => Container(
    padding: const EdgeInsets.symmetric(vertical: 14, horizontal: 18),
    decoration: BoxDecoration(
      color: Colors.white,
      borderRadius: BorderRadius.circular(14),
      border: Border.all(color: device.allowed ? ocean : border),
    ),
    child: LayoutBuilder(
      builder: (context, bounds) {
        final compact = bounds.maxWidth < 430;
        final identity = Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(
              children: [
                const Icon(Icons.computer_rounded, size: 20, color: ocean),
                const SizedBox(width: 8),
                const Text('本机', style: TextStyle(fontWeight: FontWeight.w700)),
                const SizedBox(width: 8),
                Flexible(
                  child: Text(
                    device.name,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(fontWeight: FontWeight.w500),
                  ),
                ),
                const SizedBox(width: 12),
                Icon(
                  Icons.circle,
                  size: 8,
                  color: device.online
                      ? const Color(0xff149775)
                      : const Color(0xffa4afbd),
                ),
                const SizedBox(width: 5),
                Text(
                  device.online ? '在线' : '离线',
                  style: TextStyle(
                    fontSize: 13,
                    color: device.online ? ocean : muted,
                  ),
                ),
              ],
            ),
            if (device.id.isNotEmpty) ...[
              const SizedBox(height: 4),
              Tooltip(
                message: device.id,
                child: SelectableText(
                  'ID  ${device.id}',
                  style: const TextStyle(fontSize: 12, color: muted),
                ),
              ),
            ],
          ],
        );
        final control = Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            const Text('允许远程控制', style: TextStyle(fontWeight: FontWeight.w600)),
            const SizedBox(width: 10),
            Switch(
              value: device.allowed,
              onChanged: device.canToggle ? device.allow : null,
            ),
          ],
        );
        return Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            if (compact) ...[
              identity,
              control,
            ] else
              Row(
                children: [
                  Expanded(child: identity),
                  const SizedBox(width: 10),
                  control,
                ],
              ),
            Wrap(
              spacing: 8,
              runSpacing: 4,
              crossAxisAlignment: WrapCrossAlignment.center,
              children: [
                _modeButton(context),
                if (device.allowed && device.windowsSession != null)
                  Text(switch (device.windowsSession) {
                    'console' => '本地控制台',
                    'rdp' => 'RDP 桌面',
                    'ica' => 'Citrix ICA 桌面',
                    'disconnected' => '会话已断开',
                    'locked' => '已锁屏',
                    _ => '桌面不可用',
                  }, style: const TextStyle(color: muted, fontSize: 13)),
                if (device.dxgiResult case final int code
                    when device.allowed &&
                        device.online &&
                        device.worker == 'ready')
                  Text(
                    code == 0
                        ? '采集 · DXGI'
                        : '采集 · GDI（DXGI 0x${code.toRadixString(16).toUpperCase().padLeft(8, '0')}）',
                    style: const TextStyle(color: muted, fontSize: 13),
                  ),
                if (device.showMacPermissions) ...[
                  _permission(
                    '屏幕录制',
                    device.macosScreenRecording,
                    'screenRecording',
                  ),
                  _permission(
                    '辅助功能',
                    device.macosAccessibility,
                    'accessibility',
                  ),
                ],
              ],
            ),
            const SizedBox(height: 6),
            Row(
              children: [
                Expanded(
                  child: Text(
                    _description,
                    style: TextStyle(
                      fontSize: 13,
                      color: device.error == null && device.modeError == null
                          ? muted
                          : const Color(0xff894018),
                    ),
                  ),
                ),
                if (device.error != null || device.state == 'disabled')
                  TextButton(onPressed: onRetry, child: const Text('重试')),
              ],
            ),
          ],
        );
      },
    ),
  );
}

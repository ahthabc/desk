import 'package:material_ui/material_ui.dart';

import 'design.dart';
import 'desk_session.dart';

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
    if (device.changing) return device.allowed ? '正在关闭远程控制…' : '正在开启远程控制…';
    switch (device.state) {
      case '':
        return '正在登记本机…';
      case 'pending':
        if (!device.online) return '尚未连上服务器，请检查网络。管理员审批通过后，每次连接仍需本机确认。';
        return '等待管理员审批。审批通过后，每次连接仍需在本机确认。';
      case 'disabled':
        return '管理员已禁用本机，请联系管理员重新启用。';
      case 'deleted':
        return '本机已被移除，请联系管理员。';
      case 'active':
        if (!device.online) return '正在重新连接服务器，暂时无法接收远程连接。';
        if (!device.allowed) return '开启后，仅已获授权的用户可请求连接，每次连接都需在本机确认。';
        return switch (device.worker) {
          'ready' => '每次连接都需在本机确认。关闭开关会断开当前远程连接。',
          'REASON_PERMISSION_NOT_GRANTED' => '请在系统设置中授予屏幕录制和辅助功能权限。每次连接仍需确认。',
          'REASON_UNSUPPORTED_ENVIRONMENT' => '当前桌面环境不支持远程控制。',
          _ => '桌面暂不可用，请检查系统权限。每次连接都需在本机确认。',
        };
      default:
        return '本机暂时无法接受远程连接，请检查服务器状态。';
    }
  }

  @override
  Widget build(BuildContext context) => Container(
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
            const SizedBox(height: 6),
            Row(
              children: [
                Expanded(
                  child: Text(
                    _description,
                    style: TextStyle(
                      fontSize: 13,
                      color: device.error == null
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

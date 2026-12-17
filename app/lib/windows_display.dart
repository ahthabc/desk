import 'dart:convert';
import 'dart:io';

import 'package:material_ui/material_ui.dart';

import 'design.dart';

/// Runs a program and waits for its exit. A test puts its own here to see the
/// words the settings give desk-agent.
@visibleForTesting
Future<ProcessResult> Function(String executable, List<String> arguments)?
displayAgentRun;

Future<ProcessResult> _run(String executable, List<String> arguments) =>
    Process.run(
      executable,
      arguments,
      stdoutEncoding: utf8,
      stderrEncoding: utf8,
    );

/// desk-agent says why it could not; its words are worth more than a guess.
class _AgentFailure implements Exception {
  const _AgentFailure(this.reason);
  final String reason;

  @override
  String toString() => reason;
}

String _refusal(ProcessResult result) {
  final text = '${result.stderr}'.trim().replaceFirst(
    RegExp(r'^Error:\s*'),
    '',
  );
  return text.isEmpty ? '退出代码 ${result.exitCode}' : text;
}

Future<String> _manageDisplay(String action) async {
  final ProcessResult result;
  try {
    // Two words and no more: the agent answers `display` and one action.
    result = await (displayAgentRun ?? _run)(
      '${File(Platform.resolvedExecutable).parent.path}\\desk-agent.exe',
      ['display', action],
    );
  } on ProcessException catch (e) {
    throw _AgentFailure(e.message);
  }
  if (result.exitCode != 0) throw _AgentFailure(_refusal(result));
  return '${result.stdout}'.trim();
}

class WindowsDisplaySetting extends StatefulWidget {
  const WindowsDisplaySetting({
    super.key,
    required this.enabled,
    this.invoke = _manageDisplay,
  });
  final bool enabled;
  final Future<String> Function(String) invoke;
  @override
  State<WindowsDisplaySetting> createState() => _WindowsDisplaySettingState();
}

class _WindowsDisplaySettingState extends State<WindowsDisplaySetting> {
  String _state = 'checking';
  bool _busy = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    _run('status');
  }

  Future<void> _run(String action) async {
    if (_busy || (action != 'status' && !widget.enabled)) return;
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      final state = await widget.invoke(action);
      if (!mounted) return;
      setState(() => _state = state);
    } catch (e) {
      if (mounted) {
        setState(() {
          _state = 'unknown';
          _error = switch (e) {
            _AgentFailure(:final reason) =>
              action == 'status' ? '无法读取显示设备：$reason' : '操作未完成：$reason',
            _ =>
              action == 'status'
                  ? '无法读取显示设备，请检查 Desk 安装。'
                  : '操作取消或未完成。请检查网络和管理员确认后刷新设备状态。',
          };
        });
      }
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Future<void> _confirm(bool add) async {
    final ok = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        scrollable: true,
        title: Text(add ? '添加虚拟显示器？' : '移除 Desk 虚拟显示器？'),
        content: Text(
          add
              ? '经 Windows 管理员批准后，Desk 将从 GitHub 下载并校验 VirtualDrivers 的 Virtual Display Driver 26.12.3。驱动会持续提供虚拟屏幕，可能改变屏幕排列。请在拔掉物理显示器前测试连接。'
              : '只移除 Desk 创建的显示设备。若没有其他显示器，远控画面可能立即中断。驱动包仍保留在 Windows 驱动程序存储中。',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context, false),
            child: const Text('取消'),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(context, true),
            child: Text(add ? '下载并安装' : '确认移除'),
          ),
        ],
      ),
    );
    if (ok == true && mounted && widget.enabled) {
      await _run(add ? 'install' : 'remove');
    }
  }

  @override
  Widget build(BuildContext context) {
    final add = _state == 'absent';
    final manageable = add || _state == 'ready' || _state == 'pending';
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Row(
          children: [
            const Expanded(
              child: Text(
                '无显示器远控',
                style: TextStyle(fontWeight: FontWeight.w600),
              ),
            ),
            IconButton(
              tooltip: '刷新显示设备',
              onPressed: _busy ? null : () => _run('status'),
              icon: const Icon(Icons.refresh),
            ),
          ],
        ),
        Text(
          _busy
              ? '正在处理显示设备…'
              : switch (_state) {
                  'absent' =>
                    '添加虚拟显示器后，Windows 可在没有物理屏幕时提供桌面画面。需要已登录且已解锁的用户会话。',
                  'ready' => '虚拟显示驱动已启动。请在 Windows 显示设置中确认虚拟屏幕已启用，Desk 共享主显示器。',
                  'pending' => '虚拟设备已注册，驱动尚未启动。请检查设备管理器或重启后刷新。',
                  'external' => '检测到其他程序安装的虚拟显示驱动。请在原程序中管理，避免重复安装。',
                  _ => '未确认虚拟显示器状态。',
                },
          style: const TextStyle(color: muted, fontSize: 13),
        ),
        if (_error != null) Notice(_error!),
        if (manageable) ...[
          const SizedBox(height: 10),
          OutlinedButton.icon(
            onPressed: _busy || !widget.enabled ? null : () => _confirm(add),
            icon: Icon(add ? Icons.add : Icons.remove),
            label: Text(add ? '添加虚拟显示器' : '移除虚拟显示器'),
          ),
        ],
      ],
    );
  }
}

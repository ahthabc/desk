import 'dart:async';
import 'dart:math' as math;
import 'dart:ui' show AppExitResponse, ViewFocusEvent, ViewFocusState;

import 'package:flutter/foundation.dart' show defaultTargetPlatform;
import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'desk_session.dart';
import 'diagnostics.dart';
import 'remote.dart';

String _explain(String reason) => switch (reason) {
  'RDP_UNREACHABLE' => '无法直连 Windows，请检查 RDP 地址、端口和内网或 VPN 连接',
  'RDP_NLA_REQUIRED' => '远端未接受图形登录，请返回并使用网络级身份验证（NLA）',
  'RDP_NEGOTIATION' => '无法协商远程桌面连接，请检查远端的 RDP 配置和登录方式',
  'RDP_AUTH' => 'Windows 身份验证失败，请检查账号、密码和远程登录权限',
  'RDP_TLS' => '无法验证远端 TLS 连接，请核对地址、证书有效期和 SHA-256 指纹',
  'RDP_DISPLAY' => '无法显示 Windows 远程桌面，请检查远端显示配置',
  'NOT_AUTHORIZED' => '当前账号没有访问这台设备的权限',
  'DEVICE_OFFLINE' => '设备已离线，请确认设备已开机并联网',
  'DEVICE_BUSY' => '设备正被其他会话占用，请稍后重试',
  'NO_ACTIVE_SESSION' => '远端未找到可用的本地桌面或活动远程会话，请确认已登录并等待桌面就绪',
  'DESKTOP_UNAVAILABLE' => '远端桌面暂不可用，请检查锁屏、安全桌面或显示器状态',
  'UNSUPPORTED_ENVIRONMENT' => '不支持远端当前的桌面环境',
  'RECONNECT_REFUSED' => '无法恢复之前的会话，请重新连接',
  'PERMISSION_NOT_GRANTED' => '远端未授予屏幕录制或辅助功能权限',
  'TICKET_INVALID' => '连接票据无效或已过期，请重新连接',
  'CONNECT_FAILED' => '无法建立连接，请检查两端的网络',
  'VERSION_MISMATCH' => '两端协议版本不兼容，请更新客户端',
  'REVOKED' => '权限已收回，或管理员已断开会话',
  'AUTH_CONFIRM_TIMEOUT' => '远端未能及时向服务器确认授权',
  'LOCAL_SESSION_CHANGED' => '远端用户已切换、注销或会话已断开，请刷新设备列表后重新选择',
  'CHANNEL_LOST' => '网络连接已中断，请重新连接',
  'BYE' => '对方已断开连接',
  'NOT_CONNECTED' => '未发起连接',
  'ESTABLISH_TIMEOUT' => '建立连接超时',
  'LOST_CONTACT' => '远端与服务器失去联系',
  'CORE_UNAVAILABLE' => '远程组件加载失败，请检查 Desk 安装',
  _ => '无法继续访问远端桌面，请重新连接',
};

class RemoteView extends StatefulWidget {
  const RemoteView({
    super.key,
    required this.device,
    this.desktop,
    this.rdpHost,
    required this.origin,
    required this.remote,
    required this.issue,
    required this.onExit,
    this.onReselect,
    this.onWindowsLogin,
    this.onConsoleChange,
    this.afterLogon = false,
  });
  final Device device;
  final WindowsDesktop? desktop;
  final String origin;
  final String? rdpHost;
  final Remote remote;
  final IssueTicket issue;
  final VoidCallback onExit;
  final VoidCallback? onReselect;
  final VoidCallback? onWindowsLogin;
  final Future<bool> Function(bool Function() active)? onConsoleChange;
  final bool afterLogon;
  @override
  State<RemoteView> createState() => _RemoteViewState();
}

class _RemoteViewState extends State<RemoteView> with WidgetsBindingObserver {
  static const _keyboardChannel = OptionalMethodChannel('desk/remote_keyboard');
  bool _keyboardActive = false;
  final _focus = FocusNode();
  final _horizontal = ScrollController();
  final _vertical = ScrollController();
  late RemoteInfo _info;
  bool _fit = true, _foreground = true;
  int _buttons = 0;
  int? _pressedPointer;
  final _keys = <int>{};
  Offset _wheelRemainder = Offset.zero;
  Future<void>? _closing;
  bool _leaving = false;
  Stopwatch? _logonInteraction;
  bool _changingConsole = false;
  bool _initialScreen = true;

  bool get _visible =>
      _info.phase == RemotePhase.active &&
      _info.textureId >= 0 &&
      _info.width > 0 &&
      _info.height > 0;
  bool get _enabled =>
      _closing == null &&
      _foreground &&
      _visible &&
      widget.device.control &&
      _info.canControl;

  @override
  void initState() {
    super.initState();
    _focus.addListener(_syncKeyboard);
    WidgetsBinding.instance.addObserver(this);
    _info = widget.remote.value;
    widget.remote.addListener(_changed);
    _start();
  }

  Future<void> _start() async {
    try {
      await widget.remote.start(widget.origin, widget.issue);
    } catch (_) {
      if (!mounted || _closing != null) return;
      setState(
        () => _info = const RemoteInfo(
          phase: RemotePhase.ended,
          reason: 'CORE_UNAVAILABLE',
        ),
      );
      unawaited(_close());
    }
  }

  void _changed() {
    final wasEnabled = _enabled;
    final previousGeneration = _info.generation;
    final next = widget.remote.value;
    // Only the original sign-in screen can initiate this one-time request.
    // A later lock, UAC prompt or user switch must not start a new connection.
    if (next.phase == RemotePhase.reconnecting ||
        (_info.phase == RemotePhase.paused &&
            next.phase != RemotePhase.paused &&
            next.phase != RemotePhase.ended) ||
        (_info.phase == RemotePhase.active &&
            (next.phase == RemotePhase.waiting ||
                (next.phase == RemotePhase.active &&
                    previousGeneration != next.generation)))) {
      _initialScreen = false;
    }
    final change = widget.onConsoleChange;
    final recover =
        change != null &&
        _initialScreen &&
        _logonInteraction != null &&
        _logonInteraction!.elapsed < const Duration(seconds: 15) &&
        !_leaving &&
        _foreground &&
        // The native session can pause and end between two UI polls.
        (_info.phase == RemotePhase.active ||
            (_info.phase == RemotePhase.paused &&
                _info.reason == 'DESKTOP_UNAVAILABLE')) &&
        next.phase == RemotePhase.ended &&
        next.reason == 'LOCAL_SESSION_CHANGED';
    if (change != null &&
        next.phase == RemotePhase.ended &&
        next.reason == 'LOCAL_SESSION_CHANGED') {
      // The first condition that failed, in the order they are checked above.
      final skipped = recover
          ? null
          : !_initialScreen
          ? 'not_first_screen'
          : _logonInteraction == null
          ? 'no_input'
          : _logonInteraction!.elapsed >= const Duration(seconds: 15)
          ? 'input_too_old'
          : _leaving
          ? 'leaving'
          : !_foreground
          ? 'background'
          : 'phase=${_info.phase.name}';
      Diagnostics.note(
        skipped == null
            ? 'handoff stage=lookup'
            : 'handoff stage=skipped reason=$skipped',
      );
    }
    setState(() {
      _changingConsole = recover;
      _info = recover
          ? const RemoteInfo(phase: RemotePhase.reconnecting)
          : next;
    });
    _syncKeyboard();
    // Polling can observe two active frames on either side of a pause.
    if (wasEnabled && (!_enabled || previousGeneration != _info.generation)) {
      _release();
    }
    if (recover) {
      unawaited(_changeConsole(change, next));
    } else if (_info.phase == RemotePhase.ended) {
      unawaited(_close());
    }
  }

  Future<void> _changeConsole(
    Future<bool> Function(bool Function() active) change,
    RemoteInfo ended,
  ) async {
    try {
      await _close();
      bool active() => mounted && !_leaving && _foreground;
      if (active() && await change(active)) return;
    } on DeskError {
      // Keep manual recovery available if refreshing the inventory failed.
    }
    if (mounted && !_leaving) {
      setState(() {
        _changingConsole = false;
        _info = ended;
      });
    }
  }

  void _release() {
    _buttons = 0;
    _pressedPointer = null;
    _keys.clear();
    _wheelRemainder = Offset.zero;
    if (widget.device.control && _closing == null) widget.remote.focusLost();
  }

  // Recency only limits when to refresh the inventory. It proves no identity.
  void _interacted() {
    if (widget.onConsoleChange != null && _initialScreen) {
      (_logonInteraction ??= Stopwatch()..start()).reset();
    }
  }

  // Only the focused video surface owns physical keys. Text fields and
  // toolbar controls must retain the normal local input method.
  void _syncKeyboard({bool closing = false}) {
    if (defaultTargetPlatform != TargetPlatform.windows) return;
    final active = !closing && _enabled && _focus.hasPrimaryFocus;
    if (active == _keyboardActive) return;
    _keyboardActive = active;
    unawaited(_keyboardChannel.invokeMethod<void>('setActive', active));
  }

  void _setForeground(bool active) {
    if (_foreground && !active) _release();
    _foreground = active;
    _syncKeyboard();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) =>
      _setForeground(state == AppLifecycleState.resumed);
  @override
  void didChangeViewFocus(ViewFocusEvent event) {
    if (event.viewId == View.of(context).viewId) {
      _setForeground(event.state == ViewFocusState.focused);
    }
  }

  @override
  Future<AppExitResponse> didRequestAppExit() async {
    _leaving = true;
    await _close();
    return AppExitResponse.exit;
  }

  Future<void> _close() {
    if (_closing != null) return _closing!;
    _syncKeyboard(closing: true);
    widget.remote.removeListener(_changed);
    if (_enabled) _release();
    return _closing = Future.microtask(widget.remote.close);
  }

  Future<void> _leave(VoidCallback next) async {
    if (_leaving) return;
    _leaving = true;
    await _close();
    if (mounted) next();
  }

  Future<void> _exit() => _leave(widget.onExit);

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    _focus.removeListener(_syncKeyboard);
    unawaited(_close());
    _horizontal.dispose();
    _vertical.dispose();
    _focus.dispose();
    super.dispose();
  }

  KeyEventResult _keyboard(FocusNode node, KeyEvent event) {
    if (!_enabled || !node.hasPrimaryFocus) {
      return KeyEventResult.ignored;
    }
    final hid = event.physicalKey.usbHidUsage;
    if (hid < 0x70004 || hid > 0x700e7) return KeyEventResult.ignored;
    // A held key can still generate repeat events after a pause or blur.
    // Only forward repeats and releases for presses in the current desktop.
    if (event is KeyDownEvent && !event.synthesized) {
      _interacted();
      _keys.add(hid);
    } else if (!_keys.contains(hid)) {
      return KeyEventResult.handled;
    }
    if (event is KeyUpEvent) _keys.remove(hid);
    widget.remote.key(hid & 0xffff, event is! KeyUpEvent);
    return KeyEventResult.handled;
  }

  void _pointer(PointerEvent event, Size size) {
    if (!_enabled) return;
    if (event is PointerDownEvent) {
      if (_pressedPointer != null) return;
      _interacted();
      _pressedPointer = event.pointer;
      _focus.requestFocus();
    } else if (event is! PointerHoverEvent &&
        event.pointer != _pressedPointer) {
      return;
    }
    if (event is PointerUpEvent) _pressedPointer = null;
    final point = event.localPosition;
    widget.remote.move(
      (point.dx / size.width).clamp(0.0, 1.0),
      (point.dy / size.height).clamp(0.0, 1.0),
    );
    // PointerMove can include a second press or release during a drag.
    if (event is PointerHoverEvent) return;
    for (var i = 0; i < 3; i++) {
      final mask = 1 << i;
      if ((event.buttons ^ _buttons) & mask != 0) {
        widget.remote.button(i + 1, event.buttons & mask != 0);
      }
    }
    _buttons = event.buttons;
  }

  void _wheel(Offset delta) {
    if (!_enabled) return;
    // Flutter supplies logical pixels (positive down). Desk expects steps
    // (positive up). Retain sub-step trackpad movement between events.
    final steps = _wheelRemainder + Offset(delta.dx, -delta.dy) / 20;
    final whole = Offset(
      steps.dx.truncateToDouble(),
      steps.dy.truncateToDouble(),
    );
    _wheelRemainder = steps - whole;
    if (whole != Offset.zero) {
      widget.remote.wheel(whole.dx.clamp(-100, 100), whole.dy.clamp(-100, 100));
    }
  }

  Widget _frame(Size size) => SizedBox.fromSize(
    size: size,
    child: Listener(
      behavior: HitTestBehavior.opaque,
      onPointerDown: (e) => _pointer(e, size),
      onPointerMove: (e) => _pointer(e, size),
      onPointerHover: (e) => _pointer(e, size),
      onPointerUp: (e) => _pointer(e, size),
      onPointerCancel: (_) => _release(),
      onPointerSignal: (event) {
        if (event is PointerScrollEvent && _enabled) {
          GestureBinding.instance.pointerSignalResolver.register(
            event,
            (_) => _wheel(event.scrollDelta),
          );
        }
      },
      onPointerPanZoomUpdate: (e) => _wheel(-e.panDelta),
      child: MouseRegion(
        // ScreenCaptureKit already composites the pointer into Mac frames.
        cursor:
            widget.device.os == 'macOS' &&
                widget.device.control &&
                _info.canControl
            ? SystemMouseCursors.none
            : MouseCursor.defer,
        child: Texture(
          textureId: _info.textureId,
          filterQuality: _fit ? FilterQuality.low : FilterQuality.none,
        ),
      ),
    ),
  );

  Widget _screen(BuildContext context, BoxConstraints bounds) {
    final pixels = Size(_info.width.toDouble(), _info.height.toDouble());
    final scale = _fit
        ? math.min(
            bounds.maxWidth / pixels.width,
            bounds.maxHeight / pixels.height,
          )
        : 1 / MediaQuery.devicePixelRatioOf(context);
    final frame = _frame(pixels * scale);
    if (_fit ||
        (pixels.width * scale <= bounds.maxWidth &&
            pixels.height * scale <= bounds.maxHeight)) {
      return Center(child: frame);
    }
    // Keep local panning controls outside the input surface. A scrollbar
    // painted over the texture would also send the drag to the remote host.
    Widget scrollbar(Axis axis, ScrollController controller, Widget content) =>
        RawScrollbar(
          controller: controller,
          thumbVisibility: true,
          interactive: true,
          thumbColor: Colors.white60,
          thickness: 9,
          radius: const Radius.circular(5),
          notificationPredicate: (event) => event.metrics.axis == axis,
          child: content,
        );
    final viewport = Padding(
      padding: const EdgeInsets.only(right: 12, bottom: 12),
      child: Center(
        child: SingleChildScrollView(
          scrollDirection: Axis.horizontal,
          controller: _horizontal,
          child: SingleChildScrollView(controller: _vertical, child: frame),
        ),
      ),
    );
    return ScrollConfiguration(
      behavior: ScrollConfiguration.of(context).copyWith(scrollbars: false),
      child: scrollbar(
        Axis.vertical,
        _vertical,
        scrollbar(Axis.horizontal, _horizontal, viewport),
      ),
    );
  }

  void _sendCtrlAltDelete() {
    if (!_enabled) return;
    _release();
    if (widget.rdpHost == null) {
      if (widget.desktop?.canRequestSas == true) {
        widget.remote.requestSas();
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(
            content: Text(
              _info.secure
                  ? '已请求 Windows 安全界面。系统策略决定是否响应。'
                  : '已请求 Windows 安全界面。系统策略决定是否响应，安全界面需在本机操作。',
            ),
          ),
        );
      }
      return;
    }
    const chord = [0xe0, 0xe2, 0x4c];
    for (final usage in chord) {
      widget.remote.key(usage, true);
    }
    for (final usage in chord.reversed) {
      widget.remote.key(usage, false);
    }
    _focus.requestFocus();
  }

  Widget _status() {
    final paused = _info.phase == RemotePhase.paused;
    final rdpEnded =
        widget.rdpHost != null &&
        const {'CHANNEL_LOST', 'BYE'}.contains(_info.reason);
    final recovery =
        widget.device.os == 'Windows' &&
        widget.onReselect != null &&
        _info.phase == RemotePhase.ended &&
        const {
          'LOCAL_SESSION_CHANGED',
          'NO_ACTIVE_SESSION',
          'DESKTOP_UNAVAILABLE',
        }.contains(_info.reason);
    final login = widget.onWindowsLogin;
    final offerLogin =
        login != null &&
        widget.rdpHost == null &&
        widget.device.os == 'Windows' &&
        widget.device.control &&
        (recovery || (paused && _info.reason == 'DESKTOP_UNAVAILABLE'));
    final (title, description) = switch (_info.phase) {
      RemotePhase.connecting when widget.rdpHost != null => (
        '正在连接 Windows',
        '正在协商 RDP 并验证远端身份',
      ),
      RemotePhase.waiting when widget.rdpHost != null => (
        '等待 Windows 画面',
        '正在准备远程桌面',
      ),
      RemotePhase.connecting => ('正在建立连接', '正在验证授权并连接远端设备'),
      RemotePhase.waiting when widget.afterLogon => (
        '等待用户桌面',
        '正在核对无人值守设置和后台权限。验证通过后将自动进入用户桌面。',
      ),
      RemotePhase.waiting => ('等待远端画面', '如远端出现连接请求，请在设备上确认'),
      RemotePhase.active => ('正在接收画面', '等待远端发送第一帧'),
      RemotePhase.paused
          when widget.device.os == 'Windows' &&
              _info.reason == 'DESKTOP_UNAVAILABLE' =>
        ('等待 Windows 桌面恢复', '锁屏、UAC 提示或显示器切换会暂停画面。原桌面恢复后可继续操作。'),
      RemotePhase.paused => (
        '画面已暂停',
        _explain(_info.reason.isEmpty ? 'DESKTOP_UNAVAILABLE' : _info.reason),
      ),
      RemotePhase.reconnecting when _changingConsole => (
        '正在切换 Windows 桌面',
        '正在刷新控制台并重新验证设备身份和访问权限',
      ),
      RemotePhase.reconnecting => ('正在重新连接', '网络中断，正在尝试恢复会话'),
      RemotePhase.ended when rdpEnded => (
        'RDP 连接已断开',
        '可使用原 Windows 账号重新登录。是否恢复原会话取决于被控电脑的设置。',
      ),
      RemotePhase.ended => ('会话已结束', _explain(_info.reason)),
    };
    return Center(
      child: SingleChildScrollView(
        padding: const EdgeInsets.all(20),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            if (_info.phase == RemotePhase.ended ||
                _info.phase == RemotePhase.paused)
              Icon(
                _info.phase == RemotePhase.ended
                    ? Icons.link_off_rounded
                    : Icons.pause_circle_outline_rounded,
                color: Colors.white70,
                size: 42,
              )
            else
              const CircularProgressIndicator(
                color: Color(0xff68e1c3),
                strokeWidth: 3,
              ),
            const SizedBox(height: 20),
            Text(
              title,
              style: const TextStyle(
                color: Colors.white,
                fontSize: 21,
                fontWeight: FontWeight.w600,
              ),
            ),
            const SizedBox(height: 8),
            Text(
              recovery && _info.reason == 'LOCAL_SESSION_CHANGED'
                  ? '远端用户已切换、RDP 已断开或桌面进程已退出。请重新选择桌面，必要时先登录 Windows。'
                  : description,
              textAlign: TextAlign.center,
              style: const TextStyle(color: Colors.white70),
            ),
            if (offerLogin)
              Padding(
                padding: const EdgeInsets.only(top: 12),
                child: Text(
                  paused
                      ? '需要解锁时，可断开当前会话，通过内网或 VPN 登录 Windows。'
                      : '若 RDP 已断开，可通过内网或 VPN 重新登录 Windows。',
                  textAlign: TextAlign.center,
                  style: const TextStyle(color: Colors.white70),
                ),
              ),
            if (_info.phase == RemotePhase.ended || offerLogin)
              Padding(
                padding: const EdgeInsets.only(top: 24),
                child: Wrap(
                  alignment: WrapAlignment.center,
                  spacing: 12,
                  runSpacing: 8,
                  children: [
                    if (recovery)
                      FilledButton(
                        onPressed: () => _leave(widget.onReselect!),
                        child: Text(
                          widget.device.desktops.isEmpty ? '刷新并重新连接' : '重新选择桌面',
                        ),
                      ),
                    if (offerLogin)
                      FilledButton.icon(
                        onPressed: () => _leave(login),
                        icon: const Icon(Icons.login, size: 18),
                        label: Text(paused ? '断开并使用 RDP 登录' : '使用独立 RDP 登录'),
                      ),
                    if (!recovery && !paused)
                      FilledButton(
                        onPressed: _exit,
                        child: Text(
                          rdpEnded
                              ? '重新登录 Windows'
                              : widget.rdpHost == null
                              ? '返回设备列表'
                              : '返回登录',
                        ),
                      )
                    else if (!paused)
                      TextButton(
                        style: TextButton.styleFrom(
                          foregroundColor: Colors.white,
                        ),
                        onPressed: _exit,
                        child: const Text('返回设备列表'),
                      ),
                  ],
                ),
              ),
          ],
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final control = widget.device.control && _info.canControl;
    final ended = _info.phase == RemotePhase.ended;
    return Scaffold(
      backgroundColor: const Color(0xff0a111b),
      body: Column(
        children: [
          Container(
            color: const Color(0xff172639),
            padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 10),
            child: DefaultTextStyle.merge(
              style: const TextStyle(color: Colors.white, fontSize: 13),
              child: Row(
                children: [
                  const Icon(
                    Icons.desktop_windows_rounded,
                    color: Color(0xff6ae1bd),
                    size: 20,
                  ),
                  const SizedBox(width: 10),
                  Expanded(
                    child: Text(
                      widget.rdpHost ?? widget.device.name,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(fontWeight: FontWeight.w600),
                    ),
                  ),
                  Flexible(
                    flex: 3,
                    child: Wrap(
                      spacing: 16,
                      runSpacing: 3,
                      children: [
                        if (widget.desktop case final target?)
                          Text(target.label),
                        if (_info.phase == RemotePhase.active) ...[
                          Text(
                            control ? '完全控制' : '仅查看',
                            style: const TextStyle(color: Color(0xff6ae1bd)),
                          ),
                          if (_info.secure)
                            const Text(
                              'Windows 安全桌面',
                              style: TextStyle(color: Color(0xfff5c26b)),
                            ),
                          if (widget.rdpHost != null)
                            const Text('RDP · TLS')
                          else ...[
                            Text(_info.direct ? '直连' : '中继'),
                            Text('${_info.rttMs} ms'),
                            Text('${_info.fps} FPS'),
                          ],
                        ],
                      ],
                    ),
                  ),
                  if (_visible &&
                      (widget.rdpHost != null ||
                          widget.desktop?.canRequestSas == true) &&
                      control)
                    IconButton(
                      tooltip: '发送 Ctrl+Alt+Delete',
                      color: Colors.white,
                      onPressed: _sendCtrlAltDelete,
                      icon: const Icon(Icons.keyboard_alt_outlined),
                    ),
                  if (_visible)
                    IconButton(
                      tooltip: _fit ? '原始大小' : '适应窗口',
                      color: Colors.white,
                      onPressed: () => setState(() => _fit = !_fit),
                      icon: Icon(
                        _fit
                            ? Icons.aspect_ratio_rounded
                            : Icons.fit_screen_rounded,
                      ),
                    ),
                  const SizedBox(width: 10),
                  FilledButton(
                    style: FilledButton.styleFrom(
                      backgroundColor: ended
                          ? const Color(0xff365269)
                          : const Color(0xffbb3949),
                    ),
                    onPressed: _exit,
                    child: Text(ended ? '返回' : '断开'),
                  ),
                ],
              ),
            ),
          ),
          Expanded(
            child: Focus(
              focusNode: _focus,
              onKeyEvent: _keyboard,
              onFocusChange: (focused) {
                if (!focused) _release();
              },
              child: _visible ? LayoutBuilder(builder: _screen) : _status(),
            ),
          ),
        ],
      ),
    );
  }
}

import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'design.dart';
import 'desk_session.dart';
import 'diagnostics.dart';
import 'login.dart' show showConnectionSettings;
import 'local_device_card.dart';
import 'login_startup.dart';
import 'remote.dart';
import 'remote_mode_dialog.dart';
import 'remote_view.dart';
import 'service_log_dialog.dart';
import 'windows_desktop_dialog.dart';
import 'windows_login.dart';
import 'windows_display.dart';

class Workspace extends StatefulWidget {
  const Workspace({
    super.key,
    required this.account,
    required this.createRemote,
  });
  final DeskSession account;
  final Remote Function() createRemote;
  @override
  State<Workspace> createState() => _WorkspaceState();
}

class _WorkspaceState extends State<Workspace> {
  bool _settings = false;
  final _query = TextEditingController();
  bool _online = false;
  Future<List<Device>>? _loading;
  List<Device>? _devices;
  String? _error;
  late final Timer _poll;
  Remote? _remote;
  Device? _selected;
  WindowsDesktop? _desktop;
  WindowsHandoff? _handoff;

  static const _menu = OptionalMethodChannel('desk/menu');
  final _hasTray =
      defaultTargetPlatform == TargetPlatform.macOS ||
      defaultTargetPlatform == TargetPlatform.windows;

  void _updateMenu() {
    final local = widget.account.localDevice;
    if (!_hasTray || local == null) return;
    unawaited(
      _menu.invokeMethod<void>('status', {
        'online': local.online,
        'mode': RemoteMode.labelOf(local),
        'visitor': local.connectedUsername,
        'canChange': local.canToggle,
        'viewing': _selected != null,
      }),
    );
  }

  Future<void> _menuAction(MethodCall call) async {
    final local = widget.account.localDevice;
    if (!mounted || local == null) return;
    if (call.method == 'stop') {
      if (local.connectedUsername != null && local.canToggle) {
        local.allow(false);
      }
      return;
    }
    // Keep an active controller view and any open confirmation intact.
    if (_selected != null || ModalRoute.of(context)?.isCurrent != true) return;
    switch (call.method) {
      case 'settings':
        _navigate(true);
      case 'mode':
        if (local.canToggle && local.connectedUsername == null) {
          unawaited(
            showDialog<void>(
              context: context,
              builder: (_) => RemoteModeDialog(device: local),
            ),
          );
        }
    }
  }

  @override
  void initState() {
    super.initState();
    if (_hasTray) {
      _menu.setMethodCallHandler(_menuAction);
      widget.account.localDevice?.addListener(_updateMenu);
      _updateMenu();
    }
    _refresh();
    _poll = Timer.periodic(const Duration(seconds: 10), (_) => _refresh());
  }

  @override
  void didUpdateWidget(Workspace oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (_hasTray &&
        oldWidget.account.localDevice != widget.account.localDevice) {
      oldWidget.account.localDevice?.removeListener(_updateMenu);
      widget.account.localDevice?.addListener(_updateMenu);
      _updateMenu();
    }
  }

  @override
  void dispose() {
    if (_hasTray) {
      widget.account.localDevice?.removeListener(_updateMenu);
      _menu.setMethodCallHandler(null);
      unawaited(_menu.invokeMethod<void>('status'));
    }
    _poll.cancel();
    _query.dispose();
    super.dispose();
  }

  Future<void> _refresh() async {
    if (_loading != null || _selected != null || _settings) return;
    final request = widget.account.devices();
    setState(() {
      _loading = request;
    });
    List<Device>? devices;
    String? error;
    try {
      devices = await request;
    } on DeskError catch (e) {
      error = e.message;
    }
    if (!mounted || _loading != request) return;
    setState(() {
      _loading = null;
      _devices = devices;
      _error = error;
    });
  }

  void _navigate(bool settings) {
    setState(() => _settings = settings);
    if (!settings) _refresh();
  }

  Future<void> _reselect({bool login = false}) async {
    final previous = _selected;
    if (previous == null) return;
    _clearRemote();
    await _refresh();
    if (!mounted ||
        _selected != null ||
        _settings ||
        _devices == null ||
        ModalRoute.of(context)?.isCurrent != true) {
      return;
    }
    final device = _devices!.where((d) => d.id == previous.id).firstOrNull;
    if (device == null || !device.online || device.os != 'Windows') {
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(device == null ? '设备已移除或访问权限已变更' : '设备已离线或系统已变更'),
        ),
      );
      return;
    }
    if (login && !device.control) {
      ScaffoldMessenger.of(context)
          .showSnackBar(const SnackBar(content: Text('登录 Windows 需要完全控制权限')));
      return;
    }
    await _connect(device, previous: previous, login: login);
  }

  Future<void> _connect(
    Device device, {
    Device? previous,
    bool login = false,
  }) async {
    final local = widget.account.localDevice;
    if (!device.online ||
        _selected != null ||
        local?.id == device.id ||
        local?.registering == true) {
      return;
    }
    WindowsDesktop? desktop;
    final requireTarget =
        previous?.desktops.isNotEmpty == true || device.desktops.isNotEmpty;
    if (!login &&
        ((previous != null &&
                (requireTarget || device.windowsDesktopState != 'ready')) ||
            device.waitingForWindows ||
            device.desktops.length > 1)) {
      final selection = await showDialog<DesktopSelection>(
        context: context,
        builder: (_) => WindowsDesktopDialog(
          account: widget.account,
          device: device,
          requireTarget: requireTarget,
        ),
      );
      if (!mounted ||
          selection == null ||
          _selected != null ||
          widget.account.localDevice?.id == device.id ||
          widget.account.localDevice?.registering == true) {
        return;
      }
      (device, desktop, :login) = selection;
    } else if (!login) {
      desktop = device.desktops.singleOrNull;
    }
    if (login && (!device.control || device.os != 'Windows')) return;
    final handoff = WindowsHandoff.forScreen(widget.account, device, desktop);
    if (desktop?.logonScreen == true) {
      Diagnostics.note(
        handoff != null
            ? 'handoff stage=armed'
            : 'handoff stage=not_armed '
                  'reason=${WindowsHandoff.refusal(device, desktop)}',
      );
    }
    setState(() {
      _handoff = handoff;
      _desktop = desktop;
      // Access may be revoked during the session. On return, render only
      // the fresh list, even if a previous poll completes out of order.
      _loading = null;
      _devices = null;
      _selected = device;
      _remote = login ? null : widget.createRemote();
    });
    _updateMenu();
  }

  Future<bool> _afterLogon(
    WindowsHandoff handoff,
    Remote previous,
    bool Function() active,
  ) async {
    bool current() =>
        mounted && _remote == previous && _handoff == handoff && active();
    if (!current()) return false;
    final next = await handoff.lookup(current);
    if (next == null || !current()) return false;
    setState(() {
      _selected = next.$1;
      _desktop = next.$2;
      _remote = widget.createRemote();
    });
    return true;
  }

  void _clearRemote() {
    setState(() {
      _handoff = null;
      _selected = null;
      _desktop = null;
      _remote = null;
    });
    _updateMenu();
  }

  void _exit() {
    _clearRemote();
    _refresh();
  }

  Widget _nav(bool settings, {bool compact = false}) {
    final current = _settings == settings;
    return TextButton.icon(
      onPressed: () => _navigate(settings),
      icon: Icon(
        settings ? Icons.tune_rounded : Icons.devices_rounded,
        size: 20,
      ),
      label: Text(settings ? '设置' : '设备'),
      style: TextButton.styleFrom(
        backgroundColor: current ? const Color(0xff204359) : Colors.transparent,
        foregroundColor: current ? mint : const Color(0xffc7d6e3),
        alignment: Alignment.centerLeft,
        minimumSize: Size(compact ? 80 : 160, 44),
        padding: EdgeInsets.symmetric(horizontal: compact ? 10 : 16),
        shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(9)),
      ),
    );
  }

  Widget _sidebar() => Container(
    color: ink,
    width: 202,
    padding: const EdgeInsets.symmetric(vertical: 28, horizontal: 18),
    child: Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        const Padding(
          padding: EdgeInsets.only(left: 12, bottom: 38),
          child: Brand(),
        ),
        _nav(false),
        const SizedBox(height: 6),
        _nav(true),
        const Spacer(),
        const Divider(color: Color(0xff334661)),
        const SizedBox(height: 14),
        Row(
          children: [
            CircleAvatar(
              backgroundColor: const Color(0xff305268),
              radius: 18,
              child: Text(
                widget.account.username.substring(0, 1).toUpperCase(),
                style: const TextStyle(
                  color: mint,
                  fontWeight: FontWeight.w600,
                ),
              ),
            ),
            const SizedBox(width: 10),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    widget.account.username,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(
                      color: Colors.white,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                  const SizedBox(height: 3),
                  Text(
                    Uri.parse(widget.account.origin).authority,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(
                      color: Color(0xffa7bbd0),
                      fontSize: 12,
                    ),
                  ),
                ],
              ),
            ),
          ],
        ),
      ],
    ),
  );

  Widget _devicesView() {
    final local = widget.account.localDevice;
    if (local == null) return _deviceList();
    return ListenableBuilder(
      listenable: local,
      builder: (context, _) => LayoutBuilder(
        builder: (context, bounds) {
          // Leave room for the empty/error view even on short windows.
          final height =
              (bounds.maxWidth < 470 ? 496.0 : 430.0) +
              48 +
              (local.showMacPermissions && bounds.maxWidth < 460
                  ? (bounds.maxWidth < 300 ? 68 : 36)
                  : 0) +
              (widget.account.warning == null ? 0 : 80);
          if (bounds.maxHeight >= height) return _deviceList(local);
          return SingleChildScrollView(
            child: SizedBox(height: height, child: _deviceList(local)),
          );
        },
      ),
    );
  }

  Widget _deviceList([LocalDevice? local]) {
    final hasLocal = local != null && local.id.isNotEmpty;
    final all =
        _devices?.where((d) => d.id != local?.id).toList() ?? <Device>[];
    final visible = all
        .where((d) => (!_online || d.online) && d.matches(_query.text))
        .toList();
    final online = all.where((d) => d.online).length;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        if (local != null) ...[
          LocalDeviceCard(
            device: local,
            onRetry: () => local.retry(widget.account),
          ),
          const SizedBox(height: 16),
        ],
        Row(
          children: [
            const Expanded(
              child: Text(
                '我的设备',
                style: TextStyle(fontSize: 25, fontWeight: FontWeight.w700),
              ),
            ),
            if (_devices != null && local?.registering != true)
              Text(
                '$online 在线  /  共 ${all.length} 台',
                style: const TextStyle(color: muted, fontSize: 13),
              ),
            const SizedBox(width: 8),
            IconButton(
              tooltip: '刷新设备',
              onPressed: _loading != null ? null : _refresh,
              icon: const Icon(Icons.refresh_rounded, size: 20),
            ),
          ],
        ),
        const SizedBox(height: 16),
        Row(
          children: [
            Expanded(
              child: TextField(
                controller: _query,
                onChanged: (_) => setState(() {}),
                decoration: InputDecoration(
                  prefixIcon: const Icon(Icons.search_rounded, size: 21),
                  hintText: '搜索设备名称、系统或 ID',
                  isDense: true,
                  suffixIcon: _query.text.isEmpty
                      ? null
                      : IconButton(
                          tooltip: '清空搜索',
                          onPressed: () => setState(_query.clear),
                          icon: const Icon(Icons.close_rounded, size: 18),
                        ),
                ),
              ),
            ),
            const SizedBox(width: 12),
            FilterChip(
              label: const Text('仅在线'),
              selected: _online,
              onSelected: (value) => setState(() => _online = value),
              avatar: const Icon(Icons.circle, size: 8, color: ocean),
              selectedColor: const Color(0xffdff6ef),
              side: const BorderSide(color: border),
            ),
          ],
        ),
        const SizedBox(height: 18),
        if (widget.account.warning != null)
          Padding(
            padding: const EdgeInsets.only(bottom: 14),
            child: Notice(widget.account.warning!),
          ),
        Expanded(
          child: Container(
            clipBehavior: Clip.antiAlias,
            decoration: BoxDecoration(
              color: Colors.white,
              borderRadius: BorderRadius.circular(14),
              border: Border.all(color: border),
            ),
            child: _error != null
                ? Center(
                    child: Column(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        Text(_error!, style: const TextStyle(color: muted)),
                        TextButton(
                          onPressed: _refresh,
                          child: const Text('重试'),
                        ),
                      ],
                    ),
                  )
                : _devices == null || local?.registering == true
                ? const Center(child: CircularProgressIndicator())
                : visible.isEmpty
                ? Center(
                    child: Column(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        const Icon(
                          Icons.desktop_windows_outlined,
                          size: 36,
                          color: muted,
                        ),
                        const SizedBox(height: 12),
                        Text(
                          all.isNotEmpty
                              ? '没有匹配的设备'
                              : hasLocal
                              ? '暂无可访问的其他设备'
                              : '暂无可访问的设备',
                          style: const TextStyle(fontWeight: FontWeight.w600),
                        ),
                        const SizedBox(height: 8),
                        if (all.isEmpty)
                          Text(
                            hasLocal ? '本机已单独列出，其他设备需管理员授权' : '请联系管理员分配设备权限',
                            style: const TextStyle(color: muted),
                          )
                        else
                          TextButton(
                            onPressed: () => setState(() {
                              _query.clear();
                              _online = false;
                            }),
                            child: const Text('清除筛选'),
                          ),
                      ],
                    ),
                  )
                : ListView.separated(
                    itemCount: visible.length,
                    separatorBuilder: (_, _) => const Divider(
                      height: 1,
                      color: border,
                      indent: 18,
                      endIndent: 18,
                    ),
                    itemBuilder: (context, i) => _DeviceRow(
                      device: visible[i],
                      connect: () => _connect(visible[i]),
                      login: () => _connect(visible[i], login: true),
                      log: () => showDialog<void>(
                        context: context,
                        builder: (_) => ServiceLogDialog(
                          account: widget.account,
                          device: visible[i],
                        ),
                      ),
                    ),
                  ),
          ),
        ),
      ],
    );
  }

  @override
  Widget build(BuildContext context) {
    final local = widget.account.localDevice;
    final body = _body(context);
    if (local == null) return body;
    // Keep the incoming session indicator reachable on Settings and while
    // this computer is also controlling a second device.
    return ListenableBuilder(
      listenable: local,
      child: body,
      builder: (context, child) => Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          if (local.connectedUsername case final user?)
            Material(
              color: const Color(0xfffff3e4),
              child: Padding(
                padding: const EdgeInsets.symmetric(
                  horizontal: 16,
                  vertical: 4,
                ),
                child: Row(
                  children: [
                    const Icon(
                      Icons.screen_share_outlined,
                      color: Color(0xff894018),
                    ),
                    const SizedBox(width: 8),
                    Expanded(
                      child: Text(
                        '正在远程访问本机 · $user',
                        overflow: TextOverflow.ellipsis,
                        style: const TextStyle(
                          color: Color(0xff783812),
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                    ),
                    TextButton(
                      onPressed: local.canToggle
                          ? () => local.allow(false)
                          : null,
                      child: const Text('断开并关闭远控'),
                    ),
                  ],
                ),
              ),
            ),
          Expanded(child: child!),
        ],
      ),
    );
  }

  Widget _body(BuildContext context) {
    if (_selected != null && _remote == null) {
      return WindowsLoginPage(
        account: widget.account,
        device: _selected!,
        onExit: _exit,
      );
    }
    if (_remote != null) {
      final device = _selected!;
      final remote = _remote!;
      final desktop = _desktop;
      final handoff = _handoff;
      return RemoteView(
        key: ObjectKey(remote),
        device: device,
        desktop: desktop,
        origin: widget.account.origin,
        remote: remote,
        issue: (key, original) => handoff != null && desktop != null
            ? handoff.issue(device, desktop, key, original)
            : widget.account.issue(device, key, original, desktop: desktop),
        onConsoleChange: handoff != null && desktop?.logonScreen == true
            ? (active) => _afterLogon(handoff, remote, active)
            : null,
        afterLogon: handoff != null && desktop?.logonScreen == false,
        onExit: _exit,
        onReselect: _reselect,
        onWindowsLogin: () => _reselect(login: true),
      );
    }
    final size = MediaQuery.sizeOf(context);
    final compact = size.width < 776 || size.height < 420;
    final body = Padding(
      padding: EdgeInsets.all(compact ? 20 : 32),
      child: _settings ? _Settings(account: widget.account) : _devicesView(),
    );
    return Scaffold(
      body: compact
          ? Column(
              children: [
                Container(
                  color: ink,
                  padding: const EdgeInsets.symmetric(
                    vertical: 8,
                    horizontal: 20,
                  ),
                  child: Row(
                    children: [
                      const Brand(),
                      const Spacer(),
                      _nav(false, compact: true),
                      _nav(true, compact: true),
                    ],
                  ),
                ),
                Expanded(child: body),
              ],
            )
          : Row(
              children: [
                _sidebar(),
                Expanded(child: body),
              ],
            ),
    );
  }
}

class _DeviceRow extends StatelessWidget {
  const _DeviceRow({
    required this.device,
    required this.connect,
    required this.login,
    required this.log,
  });
  final Device device;
  final VoidCallback connect, login, log;

  @override
  Widget build(BuildContext context) => LayoutBuilder(
    builder: (context, bounds) {
      final small = bounds.maxWidth < 620;
      final icon = switch (device.os) {
        'macOS' => Icons.desktop_mac_rounded,
        'Windows' => Icons.window_rounded,
        _ => Icons.computer_rounded,
      };
      final status = Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          Icon(
            Icons.circle,
            size: 8,
            color: device.online
                ? const Color(0xff149775)
                : const Color(0xffa4afbd),
          ),
          const SizedBox(width: 6),
          Text(
            device.online ? '在线' : '离线',
            style: TextStyle(
              fontSize: 13,
              color: device.online ? ocean : muted,
            ),
          ),
        ],
      );
      // Locked, at its logon screen or without an active session: the model
      // says which, and whether this account can open it.
      final windows = device.windowsLabel;
      final os = Text(
        windows != null
            ? 'Windows · $windows'
            : device.waitingForWindows
            ? 'Windows · 等待桌面'
            : device.desktops.isEmpty
            ? device.os
            : device.desktops.length == 1
            ? '${device.os} · ${device.desktops.single.kind}'
            : '${device.os} · ${device.desktops.length} 个桌面',
        overflow: TextOverflow.ellipsis,
        style: const TextStyle(fontSize: 13, color: muted),
      );
      final permission = Text(
        device.permission,
        style: const TextStyle(fontSize: 13, color: muted),
      );
      final dense = bounds.maxWidth < 460;
      return Padding(
        padding: EdgeInsets.symmetric(
          horizontal: dense ? 10 : 18,
          vertical: 14,
        ),
        child: Row(
          children: [
            if (!dense) ...[
              Container(
                width: 42,
                height: 42,
                decoration: BoxDecoration(
                  color: device.online ? const Color(0xffe2f5f0) : paper,
                  borderRadius: BorderRadius.circular(12),
                ),
                child: Icon(
                  icon,
                  size: 23,
                  color: device.online ? ocean : muted,
                ),
              ),
              const SizedBox(width: 14),
            ],
            Expanded(
              flex: 3,
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Tooltip(
                    message: 'ID  ${device.id}',
                    child: Text(
                      device.name,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(
                        fontWeight: FontWeight.w600,
                        fontSize: 15,
                      ),
                    ),
                  ),
                  const SizedBox(height: 4),
                  if (small)
                    Row(
                      children: [
                        Flexible(child: os),
                        const SizedBox(width: 10),
                        permission,
                      ],
                    )
                  else
                    Text(
                      device.id,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(fontSize: 11, color: muted),
                    ),
                ],
              ),
            ),
            if (!small) Expanded(child: os),
            SizedBox(width: dense ? 68 : 80, child: status),
            if (!small) SizedBox(width: 92, child: permission),
            if (device.serviceLog)
              IconButton(
                tooltip: '调阅日志',
                onPressed: log,
                icon: const Icon(Icons.article_outlined, color: ocean),
              ),
            if (device.online && device.control && device.os == 'Windows')
              IconButton(
                tooltip: '独立 RDP 登录',
                onPressed: login,
                icon: const Icon(Icons.login, color: ocean),
              ),
            if (device.online)
              FilledButton(onPressed: connect, child: const Text('连接'))
            else
              const SizedBox(
                width: 72,
                child: Center(
                  child: Text(
                    '不可用',
                    style: TextStyle(color: muted, fontSize: 13),
                  ),
                ),
              ),
          ],
        ),
      );
    },
  );
}

class _Settings extends StatefulWidget {
  const _Settings({required this.account});
  final DeskSession account;
  @override
  State<_Settings> createState() => _SettingsState();
}

class _SettingsState extends State<_Settings> {
  late final _server = TextEditingController(text: widget.account.origin);
  bool _busy = false;
  String? _error;
  @override
  void dispose() {
    _server.dispose();
    super.dispose();
  }

  Future<void> _logout({bool switchServer = false}) async {
    setState(() => _busy = true);
    try {
      await widget.account.logout(
        nextOrigin: switchServer ? _server.text : null,
      );
    } on DeskError catch (e) {
      _error = e.message;
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  /// The server, its private CA and this computer's system service, as on the
  /// sign-in form. Another address lands in the field; switching servers stays
  /// the account's own step.
  Future<void> _connectionSettings() async {
    final server = await showConnectionSettings(
      context,
      account: widget.account,
      server: _server.text,
    );
    if (!mounted || server == null) return;
    setState(() {
      _error = null;
      _server.text = server;
    });
  }

  @override
  Widget build(BuildContext context) => SingleChildScrollView(
    child: Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        const Text(
          '账号设置',
          style: TextStyle(fontSize: 25, fontWeight: FontWeight.w700),
        ),
        const SizedBox(height: 22),
        Container(
          width: 600,
          padding: const EdgeInsets.all(24),
          decoration: BoxDecoration(
            color: Colors.white,
            border: Border.all(color: border),
            borderRadius: BorderRadius.circular(14),
          ),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              const FieldLabel('当前账号'),
              SelectableText(
                widget.account.username,
                style: const TextStyle(
                  fontSize: 19,
                  fontWeight: FontWeight.w600,
                ),
              ),
              const SizedBox(height: 24),
              Row(
                children: [
                  const FieldLabel('服务器地址'),
                  const Spacer(),
                  TextButton.icon(
                    onPressed: _busy ? null : _connectionSettings,
                    icon: const Icon(Icons.tune, size: 18),
                    label: const Text('连接设置'),
                  ),
                ],
              ),
              TextField(
                controller: _server,
                enabled: !_busy,
                onChanged: (_) => setState(() => _error = null),
                decoration: const InputDecoration(
                  prefixIcon: Icon(Icons.dns_outlined, size: 20),
                ),
              ),
              const SizedBox(height: 10),
              const Text(
                '切换服务器会退出当前账号，需要重新登录。',
                style: TextStyle(fontSize: 13, color: muted),
              ),
              if (widget.account.localDevice != null) ...[
                const SizedBox(height: 8),
                const Text(
                  '系统服务入网后，本机由它提供远程控制，客户端不再单独登记这台电脑。入网和退网都在「连接设置」里。',
                  style: TextStyle(fontSize: 13, color: muted),
                ),
              ],
              if (_error != null) Notice(_error!),
              const SizedBox(height: 20),
              Wrap(
                spacing: 12,
                runSpacing: 8,
                children: [
                  FilledButton(
                    onPressed:
                        _busy || _server.text.trim() == widget.account.origin
                        ? null
                        : () => _logout(switchServer: true),
                    child: const Text('保存并切换'),
                  ),
                  OutlinedButton(
                    onPressed: _busy ? null : _logout,
                    child: const Text('退出登录'),
                  ),
                ],
              ),
              if (widget.account.localDevice case final local?) ...[
                const Divider(height: 32),
                ListenableBuilder(
                  listenable: local,
                  builder: (context, _) {
                    final enabled = !_busy && local.connectedUsername == null;
                    return Column(
                      crossAxisAlignment: CrossAxisAlignment.stretch,
                      children: [
                        LoginStartupSetting(enabled: enabled),
                        if (defaultTargetPlatform ==
                            TargetPlatform.windows) ...[
                          const Divider(height: 32),
                          WindowsDisplaySetting(enabled: enabled),
                        ],
                      ],
                    );
                  },
                ),
              ],
            ],
          ),
        ),
      ],
    ),
  );
}

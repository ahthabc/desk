import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:math';
import 'dart:typed_data';

import 'package:flutter/foundation.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:http/http.dart' as http;
import 'package:http/io_client.dart';

import 'diagnostics.dart';
import 'server_trust.dart';

part 'local_device.dart';
part 'windows_handoff.dart';

typedef Json = Map<String, dynamic>;

class DeskError implements Exception {
  const DeskError(
    this.message, {
    this.status = 0,
    this.reason = '',
    this.network = false,
  });
  final String message, reason;
  final int status;
  final bool network;
  bool get transient => network || status >= 500;
}

const _invalid = DeskError('服务器响应格式无效，请检查服务器地址');
const _expired = DeskError('登录已失效，请重新登录');

/// Only an origin is accepted. The API and the native signal client must
/// agree on the destination even if their URL parsers normalize differently.
String serverOrigin(String raw) {
  final text = raw.trim();
  final uri = Uri.tryParse(text);
  if (uri == null ||
      !RegExp(
        r'^https://[a-zA-Z0-9.\-\[\]:_]+/?$',
        caseSensitive: false,
      ).hasMatch(text) ||
      uri.host.isEmpty ||
      uri.port <= 0 ||
      uri.port > 65535 ||
      uri.authority.endsWith(':')) {
    throw const DeskError('请输入 HTTPS 服务器地址，可包含端口，不含路径');
  }
  return uri.origin;
}

String _field(Json data, String key) {
  final value = data[key];
  if (value is String && value.isNotEmpty) return value;
  throw _invalid;
}

class WindowsDesktop {
  const WindowsDesktop._(
    this.id,
    this.number,
    this.kind,
    this.locked,
    this.canRequestSas,
    this.logonScreen,
  );
  final String id, kind;
  final int number;
  final bool locked, canRequestSas;

  /// The console has no signed-in user. Listed only with a secure desktop grant.
  final bool logonScreen;

  /// The server signs the secure desktop permission into this console's tickets.
  /// The device then serves its lock screen through the secure worker, so the
  /// remote can unlock it instead of waiting for someone at the keyboard.
  bool get remoteUnlockable => locked && canRequestSas;

  String get label =>
      logonScreen ? 'Windows 登录界面 · 会话 $number' : '$kind · 会话 $number';

  static List<WindowsDesktop> parse(Object? data) {
    if (data == null) return const [];
    if (data is! List || data.length > 64) throw _invalid;
    final ids = <String>{};
    final numbers = <int>{};
    return List.unmodifiable(
      data.map((item) {
        if (item is! Json) throw _invalid;
        final id = _field(item, 'id');
        final number = item['sessionNumber'], locked = item['locked'];
        final logon = item['logonScreen'] ?? false;
        if (!RegExp(r'^[0-9a-f]{32}$').hasMatch(id) ||
            !ids.add(id) ||
            number is! int ||
            number < 1 ||
            number >= 0xffffffff ||
            !numbers.add(number) ||
            locked is! bool ||
            logon is! bool ||
            logon && item['transport'] != 'console') {
          throw _invalid;
        }
        final kind = switch (item['transport']) {
          'console' => '本地控制台',
          'rdp' => 'RDP',
          'ica' => 'Citrix ICA',
          _ => throw _invalid,
        };
        return WindowsDesktop._(
          id,
          number,
          kind,
          locked,
          item['transport'] == 'console' && item['canRequestSas'] == true,
          logon,
        );
      }),
    );
  }
}

class Device {
  Device.fromJson(Json data)
    : id = _field(data, 'id'),
      name = _field(data, 'name'),
      os = switch (data['os']) {
        'darwin' || 'macos' => 'macOS',
        'windows' => 'Windows',
        'linux' => 'Linux',
        String os when os.isNotEmpty => os,
        _ => '未知系统',
      },
      windowsDesktopState = switch (data['windowsDesktopState']) {
        String value => value,
        _ => null,
      },
      desktops = WindowsDesktop.parse(data['windowsDesktops']),
      online = data['online'] == true,
      control = data['permission'] == 'control',
      // Older servers send neither field.
      windowsSecureDesktop = switch (data['windowsSecureDesktop']) {
        'granted' ||
        'view' ||
        'device' ||
        'policy' => data['windowsSecureDesktop'] as String,
        _ => null,
      },
      windowsLogonScreen = data['windowsLogonScreen'] == true,
      desktopClient = data['desktopClient'] == true,
      serviceLog = data['serviceLog'] == true;

  final String id, name, os;
  final List<WindowsDesktop> desktops;
  final String? windowsDesktopState;

  /// The program online is Desk's own local device on that computer, signed in
  /// under a user, not the system service. It has a desktop only while that
  /// user is signed in, Desk runs there and remote control is allowed. Older
  /// servers do not say.
  final bool desktopClient;

  /// This account can read the device's service log right now: it has full
  /// control, the device is online and its agent answers the request. Older
  /// servers do not say.
  final bool serviceLog;

  /// Whether the server signs the secure desktop permission into this account's
  /// tickets for the device, and if not, what stands in the way: `view` is an
  /// account with view only, `device` a device whose agent cannot serve secure
  /// desktops (too old, or not the system service), `policy` a device the
  /// administrator has not enabled. The device itself has no switch.
  final String? windowsSecureDesktop;

  /// The device reported its console at the logon screen, with no user signed
  /// in. Reported without the permission too, so that the remote can tell a
  /// sign-in screen from a device without a desktop.
  final bool windowsLogonScreen;

  /// Every listed desktop is a locked console, whether or not the remote can
  /// unlock it.
  bool get locked =>
      desktops.isNotEmpty && desktops.every((choice) => choice.locked);

  /// The console sits at its logon screen: listed for an account with the
  /// permission, or reported without it.
  bool get logonScreen =>
      desktops.any((choice) => choice.logonScreen) ||
      desktops.isEmpty && windowsLogonScreen;

  /// Why this account cannot open the console's secure desktops, when it is
  /// locked or at its logon screen. Null with the permission, or when the
  /// server does not say.
  String? get secureDesktopBlock => switch (windowsSecureDesktop) {
    'view' => '需要完全控制权限',
    'device' => '被控端版本不支持安全桌面访问',
    'policy' => '管理员未开启安全桌面访问',
    _ => null,
  };

  /// What the Windows console is right now, and whether the remote can open
  /// it: locked, at its logon screen, or without an active session. Null when
  /// there is a desktop to choose or nothing specific to say.
  String? get windowsLabel {
    if (os != 'Windows') return null;
    final block = secureDesktopBlock;
    if (locked) {
      return desktops.any((choice) => choice.remoteUnlockable)
          ? '已锁屏 · 可远程解锁'
          : block == null
          ? '已锁屏'
          : '已锁屏 · $block';
    }
    if (desktops.isNotEmpty) {
      return desktops.length == 1 && desktops.single.logonScreen
          ? '未登录 · 可远程登录'
          : null;
    }
    if (logonScreen) return block == null ? '未登录' : '未登录 · $block';
    return windowsDesktopState == 'inactive' ? '无活动会话' : null;
  }

  bool get waitingForWindows =>
      os == 'Windows' &&
      (desktops.isNotEmpty
          ? locked && desktops.every((choice) => !choice.remoteUnlockable)
          : logonScreen ||
                const {
                  'inactive',
                  'locked',
                  'unavailable',
                }.contains(windowsDesktopState));
  final bool online, control;
  String get permission => control ? '完全控制' : '仅查看';
  bool matches(String query) {
    final q = query.trim().toLowerCase();
    return [name, id, os].any((field) => field.toLowerCase().contains(q));
  }
}

class Challenge {
  Challenge(Json data, {required bool setup})
    : token = _field(data, 'challengeToken'),
      secret = setup ? _field(data, 'secret') : null,
      uri = setup ? _field(data, 'uri') : null;
  final String token;
  final String? secret, uri;
}

class DeskSession extends ChangeNotifier {
  DeskSession({
    http.Client? client,
    DateTime Function()? now,
    this.localDevice,
    bool testProfile = false,
  }) : _key = testProfile ? _testKey : ServerTrust.standardProfile,
       _now = now ?? DateTime.now,
       _injected = client;
  // Tests inject a client. The app's own client is built per server, because
  // which private CA it trusts depends on the server that is addressed.
  final http.Client? _injected;
  http.Client? _owned;
  String? _ownedOrigin;
  Uint8List? _ownedCa;
  final Map<String, Uint8List> _trust = {};
  int _trustRevision = -1;
  final LocalDevice? localDevice;
  final DateTime Function() _now;
  late DateTime _renewAt;
  // The login keychain works with ad-hoc macOS builds without a Team ID.
  static const _storage = FlutterSecureStorage(
    mOptions: MacOsOptions(
      accountName: 'Desk',
      usesDataProtectionKeychain: false,
    ),
  );
  // Keep test credentials separate from production and stable across releases.
  static const _testKey = 'desk.desktop.account.v1.tls-test';
  static const _legacyTestKeys = [
    '$_testKey.4826bb6',
    '$_testKey.0e61b84',
    '$_testKey.1c5f42c',
  ];
  final String _key;

  /// Where the private CA certificates chosen for servers are kept.
  String get trustKey => _key;
  Json? _unattended;
  Timer? _retryLogin;
  bool _disposed = false;
  Future<void> _storageQueue = Future.value();
  String _origin = '', _username = '', _access = '', _refresh = '';
  String get origin => _origin;
  String get username => _username;
  Challenge? challenge;
  String? warning;
  Future<void>? _rotation;
  Future<void>? _logoutTask;
  bool get _leaving => _logoutTask != null;
  int _generation = 0;
  bool get signedIn => _access.isNotEmpty && !_leaving;

  /// The PEM of the private CA chosen for this server, if any.
  Future<Uint8List?> caFor(String origin) async {
    await _loadTrust();
    return _trust[origin];
  }

  Future<void> _loadTrust() {
    if (_trustRevision == ServerTrust.revision) return Future.value();
    final revision = ServerTrust.revision;
    return () async {
      Map<String, Uint8List> trust;
      try {
        trust = {
          for (final MapEntry(key: String origin, value: ServerCa ca)
              in (await ServerTrust(_key).load()).entries)
            origin: ca.pem,
        };
      } on Exception {
        // Unreadable storage leaves the system roots; the server's answer follows.
        trust = {};
      }
      // A newer reading may have landed while this one was out.
      if (revision < _trustRevision) return;
      _trust
        ..clear()
        ..addAll(trust);
      _trustRevision = revision;
    }();
  }

  http.Client _clientFor(String origin) {
    final injected = _injected;
    if (injected != null) return injected;
    final ca = _trust[origin];
    if (_owned != null && _ownedOrigin == origin && identical(_ownedCa, ca)) {
      return _owned!;
    }
    _owned?.close();
    _ownedOrigin = origin;
    _ownedCa = ca;
    return _owned = IOClient(
      HttpClient(context: trustContext(ca))
        ..connectionTimeout = const Duration(seconds: 10),
    );
  }

  Future<Json> _request(String path, {Json? body, String? access}) async {
    await _loadTrust();
    final cancel = Completer<void>();
    final request = http.AbortableRequest(
      body == null ? 'GET' : 'POST',
      Uri.parse('$_origin/api/$path'),
      abortTrigger: cancel.future,
    )..followRedirects = false;
    if (access != null) request.headers['Authorization'] = 'Bearer $access';
    if (body != null) {
      request.headers['Content-Type'] = 'application/json';
      request.bodyBytes = utf8.encode(jsonEncode(body));
    }
    final timeout = Timer(const Duration(seconds: 15), cancel.complete);
    try {
      final response = await _clientFor(_origin).send(request);
      final bytes = BytesBuilder(copy: false);
      await for (final chunk in response.stream) {
        bytes.add(chunk);
        if (bytes.length > 1024 * 1024) throw _invalid;
      }
      final status = response.statusCode;
      // Legacy Go servers return a plain-text 404. A 404 from token
      // rotation must never authorize an anonymous enrollment.
      if (status == 404 && path == 'client/register-device') {
        throw _legacyServer;
      }
      if (status >= 300 && status < 400) {
        throw const DeskError('服务器返回了重定向，请直接填写最终 HTTPS 地址');
      }
      final envelope = jsonDecode(utf8.decode(bytes.takeBytes()));
      if (envelope is! Json) throw _invalid;
      if (status != 200 || envelope['code'] != 0) {
        final message = envelope['message'];
        throw DeskError(
          switch (status) {
            401 => '登录凭据无效或已过期',
            403 => '没有访问权限',
            404 => '服务器未提供 Desk 服务，请检查地址',
            429 => '请求过于频繁，请稍后重试',
            _ => '服务器请求失败（$status）',
          },
          status: status,
          reason:
              message is String && RegExp(r'^[A-Z_]{2,48}$').hasMatch(message)
              ? message
              : '',
        );
      }
      final data = envelope['data'];
      if (data == null) return {};
      if (data is! Json) throw _invalid;
      return data;
    } on FormatException {
      throw _invalid;
    } on TlsException {
      throw DeskError(
        _trust.containsKey(_origin)
            ? '无法验证服务器证书，请检查连接设置中的 CA 证书是否与服务器匹配'
            : '无法验证服务器证书。服务器使用私有 CA 时，请在连接设置中选择 CA 证书',
      );
    } on http.RequestAbortedException {
      throw const DeskError('连接超时，请检查网络后重试', network: true);
    } on IOException {
      throw const DeskError('网络连接中断，请重试', network: true);
    } on http.ClientException {
      throw const DeskError('无法连接服务器，请检查网络和服务器地址', network: true);
    } finally {
      timeout.cancel();
    }
  }

  // Serialize policy edits with token rotation. A late refresh write must
  // never restore the previous unattended setting or overwrite a logout.
  Future<bool> _save({bool revoke = false}) {
    final clearing = _refresh.isEmpty;
    final record = jsonEncode({
      'origin': _origin,
      'username': _username,
      if (!clearing) 'refresh': _refresh,
      if (!clearing) 'unattended': ?_unattended,
    });
    final result = _storageQueue.then((_) => _write(record, clearing, revoke));
    _storageQueue = result.then<void>((_) {}, onError: (Object _) {});
    return result;
  }

  Future<bool> _write(String record, bool clearing, bool revoke) async {
    try {
      await _storage.write(key: _key, value: record);
      return true;
    } on Exception {
      if (!clearing && !revoke) {
        warning = '系统凭据存储不可用，登录状态只保留到本次退出';
        return false;
      }
      // Remove fallback records first so a failed logout write cannot revive one.
      try {
        if (_key == _testKey) {
          for (final key in _legacyTestKeys) {
            await _storage.delete(key: key);
          }
        }
        await _storage.delete(key: _key);
      } on Exception {
        warning = [?warning, '无法清除本机登录凭据，重新启动后可能自动登录'].join('。');
      }
      return false;
    }
  }

  Future<void> restore() async {
    try {
      var saved = await _storage.read(key: _key);
      if (saved == null && _key == _testKey) {
        // Newest first. A record without a refresh token means signed out.
        // Successful rotation or revocation writes only to the stable key.
        for (final key in _legacyTestKeys) {
          saved = await _storage.read(key: key);
          if (saved != null) break;
        }
      }
      if (saved == null) return;
      final data = jsonDecode(saved);
      if (data is! Json) throw _invalid;
      _origin = serverOrigin(_field(data, 'origin'));
      if (data['username'] is String) _username = data['username'];
      if (data['refresh'] == null) return;
      _username = _field(data, 'username');
      _refresh = _field(data, 'refresh');
      final policy = data['unattended'];
      _unattended = policy is Json ? policy : null;
    } on Exception {
      warning = '无法读取系统凭据，请重新登录';
      return;
    }
    await _resume();
  }

  // The OS can open Desk before the network is ready. Only retry a saved
  // refresh token, never a password, TOTP or rejected login.
  Future<void> _resume() async {
    try {
      await _rotate();
    } on DeskError catch (e) {
      if (_disposed || _leaving || _refresh.isEmpty || !e.transient) {
        rethrow;
      }
      _retryLogin?.cancel();
      _retryLogin = Timer(const Duration(seconds: 15), () async {
        try {
          await _resume();
        } on DeskError catch (e) {
          if (!_disposed) {
            warning = e.message;
            notifyListeners();
          }
        }
      });
      throw const DeskError('连接暂不可用，15 秒后将自动重试登录');
    }
  }

  Future<void> login(String server, String name, String password) async {
    if (_leaving || _rotation != null || signedIn) {
      throw const DeskError('请先退出当前账号');
    }
    final next = serverOrigin(server);
    _retryLogin?.cancel();
    // A previous restore may have failed before the old token was rotated.
    // Never carry that credential into a new login attempt.
    _refresh = '';
    _unattended = null;
    _origin = next;
    _username = name.trim().toLowerCase();
    if (_username.isEmpty || password.isEmpty) {
      throw const DeskError('请输入用户名和密码');
    }
    challenge = null;
    final data = await _request(
      'auth/login',
      body: {'username': _username, 'password': password, 'client': 'desktop'},
    );
    switch (data['step']) {
      case 'setup':
        final setup = await _request(
          'auth/totp/setup',
          body: {'challengeToken': _field(data, 'challengeToken')},
        );
        challenge = Challenge(setup, setup: true);
      case 'totp':
        challenge = Challenge(data, setup: false);
      case null:
        await _accept(data);
      default:
        throw _invalid;
    }
  }

  Future<void> verify(String code) async {
    final pending = challenge;
    if (pending == null) throw _expired;
    if (!RegExp(r'^\d{6}$').hasMatch(code)) throw const DeskError('请输入六位验证码');
    // The server consumes the challenge even when the code is incorrect.
    try {
      final data = await _request(
        pending.secret == null ? 'auth/login/totp' : 'auth/totp/activate',
        body: {'challengeToken': pending.token, 'code': code},
      );
      await _accept(data);
    } on DeskError catch (e) {
      if (e.status == 401) throw const DeskError('验证码错误或已过期，请重新登录');
      rethrow;
    } finally {
      challenge = null;
    }
  }

  Future<void> _accept(Json data) async {
    if (_disposed) return;
    final entering = !signedIn;
    final access = _field(data, 'accessToken');
    _refresh = _field(data, 'refreshToken');
    _access = access;
    // The Go API issues 15-minute access tokens. Leave time for the
    // signaling handshake after /client/sessions returns the ticket.
    _renewAt = _now().add(const Duration(minutes: 14));
    warning = null;
    await _save();
    if (_disposed) return;
    if (entering && signedIn) localDevice?._start(this);
    if (!_leaving) notifyListeners();
  }

  Json get _exchange => {'client': 'desktop', 'refreshToken': _refresh};

  Future<void> _rotate() =>
      _rotation ??= _refreshLogin().whenComplete(() => _rotation = null);

  Future<void> _refreshLogin() async {
    try {
      await _accept(await _request('auth/refresh', body: _exchange));
    } on DeskError catch (e) {
      if (e.status != 401 || _disposed) rethrow;
      await _forget(_expired.message);
      throw _expired;
    }
  }

  Future<void> _forget(String? message) async {
    localDevice?.stop();
    _generation++;
    _access = _refresh = '';
    _unattended = null;
    warning = message;
    await _save();
    if (!_leaving && !_disposed) notifyListeners();
  }

  Future<void> logout({String? nextOrigin}) =>
      _logoutTask ??= _logout(nextOrigin)
          .whenComplete(() => _logoutTask = null);

  Future<void> _logout(String? nextOrigin) async {
    _retryLogin?.cancel();
    final next = nextOrigin == null ? null : serverOrigin(nextOrigin);
    localDevice?.stop();
    String? message;
    try {
      // A refresh revokes the previous token. Wait for the replacement
      // before revoking and overwriting our local copy.
      try {
        await _rotation;
      } on DeskError {
        /* revoke whatever remains */
      }
      if (_refresh.isNotEmpty) await _request('auth/logout', body: _exchange);
    } on DeskError catch (e) {
      if (e.status != 401) message = '已在本机退出，无法确认服务器是否撤销登录';
    } finally {
      if (next != null && next != _origin) {
        _origin = next;
        _username = '';
      }
      await _forget(message);
      notifyListeners();
    }
  }

  Future<Json> _authorized(String path, int generation, {Json? body}) async {
    for (var attempt = 0; attempt < 2; attempt++) {
      if (!signedIn || generation != _generation) throw _expired;
      final token = _access;
      try {
        final result = await _request(path, body: body, access: token);
        if (!signedIn || generation != _generation) throw _expired;
        return result;
      } on DeskError catch (e) {
        if (e.status != 401 || !signedIn || generation != _generation) rethrow;
        if (token != _access) continue;
        if (attempt == 1) {
          await _forget(_expired.message);
          throw _expired;
        }
        await _rotate();
      }
    }
    throw _expired;
  }

  Future<List<Device>> devices() async {
    final generation = _generation;
    final devices = <String, Device>{};
    for (int page = 1; ; page++) {
      final data = await _authorized(
        'client/devices?page=$page&pageSize=100',
        generation,
      );
      final items = data['items'], total = data['total'];
      if (items is! List || total is! int || total < 0 || total > 1000000) {
        throw _invalid;
      }
      for (final item in items) {
        if (item is! Json) throw _invalid;
        if (item['permission'] != 'control' && item['permission'] != 'view') {
          continue;
        }
        final device = Device.fromJson(item);
        devices[device.id] = device;
      }
      if (page * 100 >= total || items.isEmpty) break;
    }
    return devices.values.toList()..sort(
      (a, b) => a.online == b.online
          ? a.name.toLowerCase().compareTo(b.name.toLowerCase())
          : (a.online ? -1 : 1),
    );
  }

  /// The latest lines of the device's service log, oldest first. The server
  /// relays them from the device and keeps none; it records who asked.
  Future<List<String>> deviceLog(Device device) async {
    final Json data;
    try {
      data = await _authorized(
        'client/devices/${device.id}/log',
        _generation,
        body: const {},
      );
    } on DeskError catch (e) {
      // The server explains in words meant for its console. Say it here.
      final message = switch (e.status) {
        403 => '需要该设备的完全控制权限',
        404 => '服务器版本不支持调阅日志',
        409 => '设备不在线，或被控端版本不支持调阅日志',
        429 => '该设备正在调阅日志，请稍后再试',
        504 => '设备未在限定时间内应答',
        _ => null,
      };
      if (message == null) rethrow;
      throw DeskError(message, status: e.status);
    }
    final lines = data['lines'];
    if (lines is! List || lines.length > 200) throw _invalid;
    return [
      for (final line in lines)
        if (line is String) line else throw _invalid,
    ];
  }

  Future<Json> issue(
    Device device,
    String publicKey,
    String reconnectOf, {
    WindowsDesktop? desktop,
  }) async {
    final generation = _generation;
    try {
      if (!signedIn) throw _expired;
      if (desktop != null && !device.desktops.contains(desktop) ||
          desktop == null && device.desktops.isNotEmpty) {
        return {'error': 'LOCAL_SESSION_CHANGED'};
      }
      if (desktop?.locked == true && desktop?.remoteUnlockable != true) {
        return {'error': 'DESKTOP_UNAVAILABLE'};
      }
      if (device.id == localDevice?.id) return {'error': 'NOT_AUTHORIZED'};
      if (_rotation != null || !_now().isBefore(_renewAt)) await _rotate();
      final data = await _authorized(
        'client/sessions',
        generation,
        body: {
          'deviceId': device.id,
          if (desktop != null) 'desktopId': desktop.id,
          'permission': device.control ? 'control' : 'view',
          'controllerPubkey': publicKey,
          if (reconnectOf.isNotEmpty) 'reconnectOf': reconnectOf,
        },
      );
      if (!signedIn || generation != _generation) throw _expired;
      return {...data, 'accessToken': _access};
    } on DeskError catch (e) {
      return {'error': e.reason.isNotEmpty ? e.reason : 'CONNECT_FAILED'};
    }
  }

  @override
  void dispose() {
    _disposed = true;
    _retryLogin?.cancel();
    localDevice?.dispose();
    _owned?.close();
    super.dispose();
  }
}

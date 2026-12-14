part of 'desk_session.dart';

const _legacyServer = DeskError('服务器不支持客户端登记', status: 404);
final _hexKey = RegExp(r'^[0-9a-f]{64}$');
final _accountId = RegExp(r'^[0-9a-f]{32}$');

String _deviceText(String raw, int limit) {
  final text = raw.trim();
  final bytes = utf8.encode(text);
  if (bytes.length <= limit) return text;
  // Do not split the last multi-byte character.
  while ((bytes[limit] & 0xc0) == 0x80) {
    limit--;
  }
  return utf8.decode(bytes.sublist(0, limit));
}

Future<Process> _launchAgent() {
  final root = File(Platform.resolvedExecutable).parent;
  final path = switch (Platform.operatingSystem) {
    'macos' => '${root.parent.path}/Helpers/desk-agent',
    'windows' => '${root.path}\\desk-agent.exe',
    'linux' => '${root.path}/desk-agent',
    _ => throw UnsupportedError('desktop platform required'),
  };
  return Process.start(path, ['desktop']);
}

// Kept in the session library so only the authenticated session can initiate
// registration. Neither the seed nor the user's credentials cross into the UI.
class LocalDevice extends ChangeNotifier {
  LocalDevice({Future<Process> Function()? launch})
    : _launch = launch ?? _launchAgent;

  final Future<Process> Function() _launch;
  Process? _process;
  StreamIterator<String>? _events;
  int _run = 0;
  DeskSession? _session;
  String _signer = '';
  bool _busy = false, _supportsModes = false;
  int _requestId = 0;
  Completer<bool>? _pending;
  bool _target = false;
  bool _targetUnattended = false;
  Timer? _ack, _retry;
  bool unattended = false;
  String? modeError, connectedUsername, windowsSession;
  int? dxgiResult;
  String name = '', id = '', state = '', worker = '';
  String? error;
  bool online = false, allowed = false;
  bool? macosScreenRecording, macosAccessibility;

  bool get showMacPermissions => defaultTargetPlatform == TargetPlatform.macOS;

  bool get changing => _busy;
  bool get canToggle => !changing && (state == 'active' || state == 'pending');
  bool get registering => state.isEmpty && error == null;

  Future<Json> _identity(String key) async {
    const storage = DeskSession._storage;
    try {
      final saved = await storage.read(key: key);
      if (saved != null) {
        final record = jsonDecode(saved) as Json;
        if (!_hexKey.hasMatch(_field(record, 'seed'))) throw _invalid;
        return record;
      }
      final rng = Random.secure();
      final seed = List.generate(
        32,
        (_) => rng.nextInt(256).toRadixString(16).padLeft(2, '0'),
      ).join();
      final record = {'seed': seed};
      final encoded = jsonEncode(record);
      await storage.write(key: key, value: encoded);
      if (await storage.read(key: key) != encoded) throw _invalid;
      return record;
    } catch (_) {
      throw const DeskError('无法安全保存或读取本机身份，请检查系统凭据存储');
    }
  }

  Json _receipt(Json data) {
    final state = _field(data, 'state');
    final signer = _field(data, 'ticketPublicKey');
    if (!{'pending', 'active', 'disabled'}.contains(state) ||
        !_hexKey.hasMatch(signer)) {
      throw _invalid;
    }
    return {
      'deviceId': _field(data, 'deviceId'),
      'state': state,
      'keyId': _field(data, 'keyId'),
      'ticketPublicKey': signer,
    };
  }

  Future<Json> _register(
    DeskSession session,
    int run,
    String key,
    Json identity,
    String publicKey,
  ) async {
    if (!_hexKey.hasMatch(publicKey)) throw _invalid;
    if (identity.containsKey('legacy')) {
      if (identity['publicKey'] != publicKey) throw _invalid;
      return _receipt(identity['legacy'] as Json);
    }
    final metadata = {
      'publicKey': publicKey,
      'hostname': name,
      'os': Platform.operatingSystem,
      'osVersion': _deviceText(Platform.operatingSystemVersion, 64),
      'clientVersion': const String.fromEnvironment(
        'FLUTTER_BUILD_NAME',
        defaultValue: '0.1.0',
      ),
    };
    try {
      return _receipt(
        await session._authorized(
          'client/register-device',
          session._generation,
          body: metadata,
        ),
      );
    } on DeskError catch (e) {
      if (!identical(e, _legacyServer) || run != _run || !session.signedIn) {
        rethrow;
      }
    }
    // Legacy enrollment is not idempotent. Persist the receipt with the
    // original key even when logout raced the response.
    final receipt = _receipt(
      await session._request('device/enroll', body: metadata),
    );
    try {
      await DeskSession._storage.write(
        key: key,
        value: jsonEncode({
          ...identity,
          'publicKey': publicKey,
          'legacy': receipt,
        }),
      );
    } catch (_) {
      throw const DeskError('本机已登记，但无法安全保存回执，请联系管理员');
    }
    return receipt;
  }

  Future<Json> _next(StreamIterator<String> events) async {
    if (!await events.moveNext().timeout(const Duration(seconds: 8))) {
      throw const DeskError('本机服务已停止');
    }
    return jsonDecode(events.current) as Json;
  }

  void retry(DeskSession session) {
    if (session.signedIn && (error != null || state == 'disabled')) {
      _start(session);
    }
  }

  Future<void> _start(DeskSession session) async {
    _shutdown();
    final run = _run;
    _session = session;
    state = '';
    modeError = null;
    error = null;
    final origin = session.origin;
    final key =
        'desk.desktop.device.v1.${base64Url.encode(utf8.encode(origin))}';
    try {
      name = _deviceText(Platform.localHostname, 128);
      if (name.isEmpty) name = Platform.operatingSystem;
      notifyListeners();
      final identity = await _identity(key);
      if (run != _run) return;
      final process = await _launch();
      process.stderr.drain<void>().ignore();
      process.stdin.done.ignore();
      if (run != _run) {
        process.kill();
        return;
      }
      _process = process;
      final events = _events = StreamIterator(
        process.stdout.transform(utf8.decoder).transform(const LineSplitter()),
      );
      process.stdin.writeln(
        jsonEncode({'op': 'init', 'seed': identity['seed']}),
      );
      final first = await _next(events);
      if (run != _run || !session.signedIn) return;
      if (first['event'] != 'key') throw _invalid;
      final receipt = await _register(
        session,
        run,
        key,
        identity,
        _field(first, 'publicKey'),
      );
      if (run != _run || !session.signedIn) return;
      id = receipt['deviceId'];
      _signer = receipt['ticketPublicKey'];
      if (receipt['state'] == 'disabled') {
        _forgetPolicy(session);
        state = 'disabled';
        _shutdown();
        notifyListeners();
        return;
      }
      process.stdin.writeln(
        jsonEncode({'op': 'start', 'server': origin, ...receipt}),
      );
      var restore = session._unattended != null;
      while (run == _run) {
        final status = await _next(events);
        if (run != _run) return;
        if (status['event'] != 'status') throw _invalid;
        final nextState = _field(status, 'state');
        final nextWorker = _field(status, 'worker');
        final windows = status['windowsSession'] as String?;
        final dxgi = status['dxgiResult'] as int?;
        final nextAllowed = status['allowed'] as bool;
        final nextOnline = status['online'] as bool;
        // Older helpers and workers that have not checked yet report no value.
        final screen = status['macosScreenRecording'] as bool?;
        final accessibility = status['macosAccessibility'] as bool?;
        _supportsModes = status['unattended'] is bool;
        final nextUnattended = nextAllowed && status['unattended'] == true;
        final connected = status['connectedUsername'] as String?;
        final pending = _pending;
        final matching =
            pending != null &&
            (!_targetUnattended
                ? nextAllowed == _target && !nextUnattended
                : status['requestId'] == _requestId);
        if (matching) {
          _ack?.cancel();
          _pending = null;
          final ok =
              nextAllowed == _target && nextUnattended == _targetUnattended;
          pending.complete(ok);
        }
        if (!matching &&
            state == nextState &&
            connectedUsername == connected &&
            unattended == nextUnattended &&
            worker == nextWorker &&
            windowsSession == windows &&
            dxgiResult == dxgi &&
            macosScreenRecording == screen &&
            macosAccessibility == accessibility &&
            allowed == nextAllowed &&
            online == nextOnline) {
          continue;
        }
        state = nextState;
        worker = nextWorker;
        windowsSession = windows;
        dxgiResult = dxgi;
        macosScreenRecording = screen;
        macosAccessibility = accessibility;
        online = nextOnline;
        allowed = nextAllowed;
        unattended = nextUnattended;
        connectedUsername = connected;
        if (state == 'deleted' || state == 'disabled' || state == 'rejected') {
          _forgetPolicy(session);
          _shutdown();
        } else if (restore && online && state == 'active') {
          restore = false;
          final policy = session._unattended;
          if (policy != null && !changing && !allowed) {
            unawaited(_change(true, automatic: true, restore: policy));
          }
        }
        notifyListeners();
      }
    } on DeskError catch (e) {
      if (run != _run) return;
      if (session._unattended != null && e.transient) {
        _fail('本机连接暂不可用，15 秒后重试');
        _retry = Timer(const Duration(seconds: 15), () => retry(session));
      } else {
        _fail(e.status == 409 ? '本机登记已失效，请联系管理员' : e.message);
      }
    } catch (_) {
      if (run == _run) _fail('无法启动或连接本机服务，请检查客户端安装');
    }
  }

  Future<String> _currentUserId() async {
    final session = _session;
    final run = _run;
    if (session == null || !session.signedIn) throw _expired;
    final data = await session._authorized('user/info', session._generation);
    if (run != _run) throw _expired;
    final uid = _field(data, 'id');
    if (!_accountId.hasMatch(uid) || data['username'] != session.username) {
      throw const DeskError('当前账号信息不一致，请重新登录');
    }
    return uid;
  }

  void _forgetPolicy(DeskSession session) {
    if (session._unattended == null) return;
    session._unattended = null;
    unawaited(session._save(revoke: true));
  }

  void allow(bool value) {
    if (value == allowed && !unattended && _session?._unattended == null) {
      return;
    }
    unawaited(_change(value));
  }

  Future<void> setUnattended() => _change(true, automatic: true);

  Future<void> _change(
    bool value, {
    bool automatic = false,
    Json? restore,
  }) async {
    final session = _session;
    final run = _run;
    if (session == null || !canToggle || _process == null) return;
    if (automatic && unattended) return;
    _busy = true;
    modeError = null;
    notifyListeners();
    var sent = false;
    try {
      String? owner;
      if (automatic) {
        if (!_supportsModes) throw const DeskError('请更新本机设备进程后再使用无人值守');
        void checkLocal() {
          if (state != 'active' || !online || connectedUsername != null) {
            throw const DeskError('请在设备已审批、在线且无人连接时设置无人值守');
          }
        }

        checkLocal();
        owner = await _currentUserId();
        if (run != _run) return;
        checkLocal();
        if (restore != null &&
            (restore['useServerPolicy'] != true ||
                restore['owner'] != owner ||
                restore['device'] != id ||
                restore['signer'] != _signer ||
                restore['origin'] != session.origin)) {
          throw const DeskError('账号、设备或服务器身份已变化，需重新设置无人值守');
        }
      }
      // Stop immediately on revocation, without waiting for the keychain.
      final changed = _command(value, automatic);
      sent = true;
      var cleared = true;
      if (restore == null && session._unattended != null) {
        session._unattended = null;
        cleared = await session._save(revoke: true);
      }
      final accepted = await changed;
      if (run != _run) return;
      if (!cleared) throw const DeskError('无法更新本机凭据，请退出登录并核对系统凭据库');
      if (!accepted) throw const DeskError('本机拒绝了模式变更，请确认会话已结束');
      if (automatic && restore == null) {
        session._unattended = {
          'owner': owner,
          'origin': session.origin,
          'device': id,
          'signer': _signer,
          'useServerPolicy': true,
        };
        if (!await session._save()) throw const DeskError('无法保存无人值守设置，已停止远控');
      }
    } on DeskError catch (e) {
      if (run != _run) return;
      modeError = e.message;
      if (restore != null && !sent && (e.transient || !online)) {
        modeError = '无法核对账号，无人值守将在 15 秒后重试';
        _retry = Timer(const Duration(seconds: 15), () {
          if (run == _run && !allowed && session._unattended == restore) {
            unawaited(_change(true, automatic: true, restore: restore));
          }
        });
      } else if (restore != null || sent) {
        _forgetPolicy(session);
        if (allowed) await _command(false, false);
      }
    } finally {
      if (run == _run) {
        _busy = false;
        notifyListeners();
      }
    }
  }

  Future<bool> _command(bool value, bool automatic) {
    final result = _pending = Completer<bool>();
    _target = value;
    _targetUnattended = automatic;
    try {
      _process!.stdin.writeln(
        jsonEncode({
          'op': 'allow',
          'value': value,
          if (automatic) ...{'unattended': true, 'requestId': ++_requestId},
        }),
      );
      _ack = Timer(const Duration(seconds: 5), () => _fail('本机服务未响应，已停止远程控制'));
    } catch (_) {
      _fail('本机服务已停止');
    }
    return result.future;
  }

  void _fail(String message) {
    _shutdown();
    state = '';
    error = message;
    notifyListeners();
  }

  void _shutdown() {
    _run++;
    _retry?.cancel();
    _ack?.cancel();
    _session = null;
    _busy = _supportsModes = unattended = false;
    _pending?.complete(false);
    _pending = null;
    _targetUnattended = false;
    connectedUsername = null;
    online = allowed = false;
    worker = '';
    windowsSession = null;
    dxgiResult = null;
    macosScreenRecording = macosAccessibility = null;
    _events?.cancel().ignore();
    _events = null;
    final process = _process;
    _process = null;
    if (process == null) return;
    try {
      process.stdin.writeln(jsonEncode({'op': 'stop'}));
      process.stdin.close().ignore();
    } catch (_) {
      process.kill();
    }
    final timeout = Timer(
      const Duration(seconds: 2),
      () => process.kill(ProcessSignal.sigkill),
    );
    process.exitCode.whenComplete(timeout.cancel).ignore();
  }

  void stop() {
    _shutdown();
    state = id = '';
    error = null;
  }

  @override
  void dispose() {
    stop();
    super.dispose();
  }
}

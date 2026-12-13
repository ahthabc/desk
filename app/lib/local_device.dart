part of 'desk_session.dart';

const _legacyServer = DeskError('服务器不支持客户端登记', status: 404);
final _hexKey = RegExp(r'^[0-9a-f]{64}$');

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
  bool? _requested;
  Timer? _ack;
  String name = '', id = '', state = '', worker = '';
  String? error;
  bool online = false, allowed = false;
  bool? macosScreenRecording, macosAccessibility;

  bool get showMacPermissions => defaultTargetPlatform == TargetPlatform.macOS;

  bool get changing => _requested != null;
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
    state = '';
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
      if (receipt['state'] == 'disabled') {
        state = 'disabled';
        _shutdown();
        notifyListeners();
        return;
      }
      process.stdin.writeln(
        jsonEncode({'op': 'start', 'server': origin, ...receipt}),
      );
      while (run == _run) {
        final status = await _next(events);
        if (run != _run) return;
        if (status['event'] != 'status') throw _invalid;
        final nextState = _field(status, 'state');
        final nextWorker = _field(status, 'worker');
        final nextAllowed = status['allowed'] as bool;
        final nextOnline = status['online'] as bool;
        // Older helpers and workers that have not checked yet report no value.
        final screen = status['macosScreenRecording'] as bool?;
        final accessibility = status['macosAccessibility'] as bool?;
        if (_requested == nextAllowed) {
          _requested = null;
          _ack?.cancel();
        }
        if (state == nextState &&
            worker == nextWorker &&
            macosScreenRecording == screen &&
            macosAccessibility == accessibility &&
            allowed == nextAllowed &&
            online == nextOnline) {
          continue;
        }
        state = nextState;
        worker = nextWorker;
        macosScreenRecording = screen;
        macosAccessibility = accessibility;
        online = nextOnline;
        allowed = nextAllowed;
        if (state == 'deleted' || state == 'disabled') _shutdown();
        notifyListeners();
      }
    } on DeskError catch (e) {
      if (run == _run) _fail(e.status == 409 ? '本机登记已失效，请联系管理员' : e.message);
    } catch (_) {
      if (run == _run) _fail('无法启动或连接本机服务，请检查客户端安装');
    }
  }

  void allow(bool value) {
    if (!canToggle || value == allowed || _process == null) return;
    _requested = value;
    try {
      _process!.stdin.writeln(jsonEncode({'op': 'allow', 'value': value}));
      _ack = Timer(const Duration(seconds: 5), () => _fail('本机服务未响应，已停止远程控制'));
      notifyListeners();
    } catch (_) {
      _fail('本机服务已停止');
    }
  }

  void _fail(String message) {
    _shutdown();
    state = '';
    error = message;
    notifyListeners();
  }

  void _shutdown() {
    _run++;
    _ack?.cancel();
    _requested = null;
    online = allowed = false;
    worker = '';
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

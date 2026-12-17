import 'dart:async';
import 'dart:convert';
import 'dart:ffi';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

import 'native_session.dart';
import 'remote.dart';
import 'server_trust.dart' show ServerTrust;

Remote createRemote() => NativeRemote(caFor: ServerTrust.standardCa);

NativeSession _deskSession(DynamicLibrary lib, String origin, Uint8List? ca) =>
    NativeSession(lib, origin, ca: ca);

class NativeRemote extends ValueNotifier<RemoteInfo> implements Remote {
  NativeRemote({this.load = loadDesk, this.caFor, this.open = _deskSession})
    : super(const RemoteInfo());
  NativeRemote.windows(
    this._login, {
    this.load = loadDesk,
    this.caFor,
    this.open = _deskSession,
  }) : super(const RemoteInfo());
  Map<String, dynamic>? _login;

  /// The PEM of the private CA chosen for a server, if any. Read when a session starts.
  final Future<Uint8List?> Function(String origin)? caFor;

  /// Opens the Desk session for a server and the CA chosen for it. Tests
  /// replace it to see what would reach the controller library.
  final NativeSession Function(DynamicLibrary lib, String origin, Uint8List? ca)
  open;

  Future<NativeSession> _open(String origin) async {
    final options = _login;
    if (options == null) {
      return open(load(), origin, await _ca(origin));
    }
    _login = null;
    try {
      return NativeSession(load(), jsonEncode(options), rdp: true);
    } finally {
      options.clear();
    }
  }

  /// A chosen CA widens the trust. When the choice cannot be read, only the
  /// system's roots remain, which is also how the sign-in request was sent.
  Future<Uint8List?> _ca(String origin) async {
    try {
      return await caFor?.call(origin);
    } on Exception {
      return null;
    }
  }

  static const _channel = MethodChannel('desk/texture');
  final DynamicLibrary Function() load;
  NativeSession? _session;
  Timer? _timer;
  int _texture = -1, _frame = 0, _generation = 0, _issued = 0;
  bool _closed = false, _started = false, _marking = false;

  @override
  Future<void> start(String origin, IssueTicket issue) async {
    if (_started || _closed) return;
    _started = true;
    try {
      final session = await _open(origin);
      _session = session;
      final texture = await _channel.invokeMethod<int>('create', session.id);
      if (texture == null || texture < 0) {
        throw StateError('texture unavailable');
      }
      if (_closed) {
        await _disposeTexture(texture);
        return;
      }
      _texture = texture;
      _timer = Timer.periodic(
        const Duration(milliseconds: 16),
        (_) => _tick(issue),
      );
      _tick(issue);
    } catch (_) {
      _end('CONNECT_FAILED');
    }
  }

  Future<void> _supply(
    IssueTicket issue,
    int request,
    String key,
    String original,
  ) async {
    Map<String, dynamic> grant;
    try {
      grant = await issue(key, original);
    } catch (_) {
      grant = {'error': 'CONNECT_FAILED'};
    }
    if (_closed || _session == null || request != _issued) return;
    try {
      if (!_session!.reply(request, grant)) {
        _session!.reply(request, {'error': 'CONNECT_FAILED'});
      }
    } catch (_) {
      _end('CONNECT_FAILED');
    }
  }

  Future<void> _mark(int frame) async {
    _marking = true;
    try {
      await _channel.invokeMethod<void>('mark', _texture);
      _frame = frame;
    } catch (_) {
      if (!_closed && _session != null) _end('CONNECT_FAILED');
    } finally {
      _marking = false;
    }
  }

  void _tick(IssueTicket issue) {
    if (_closed || _session == null) return;
    try {
      final s = _session!.poll();
      final request = s['request'] as int;
      if (request > _issued && s['publicKey'] != '') {
        _issued = request;
        unawaited(_supply(issue, request, s['publicKey'], s['reconnectOf']));
      }
      final phase = RemotePhase.values.byName(s['phase']);
      if (phase == RemotePhase.ended) {
        _end(s['reason']);
        return;
      }
      _generation = s['generation'];
      final frame = s['frame'] as int;
      if (phase == RemotePhase.active && !_marking && frame != _frame) {
        unawaited(_mark(frame));
      }
      final previous = value;
      if (previous.generation != _generation ||
          previous.phase != phase ||
          previous.direct != s['direct'] ||
          previous.width != s['width'] ||
          previous.height != s['height'] ||
          previous.fps != s['fps'] ||
          previous.rttMs != s['rttMs'] ||
          previous.canControl != s['canControl'] ||
          previous.secure != (s['secure'] == true) ||
          previous.reason != s['reason']) {
        value = RemoteInfo(
          generation: _generation,
          phase: phase,
          textureId: _texture,
          width: s['width'],
          height: s['height'],
          direct: s['direct'],
          rttMs: s['rttMs'],
          fps: s['fps'],
          canControl: s['canControl'],
          secure: s['secure'] == true,
          reason: s['reason'],
        );
      }
    } catch (_) {
      _end('CONNECT_FAILED');
    }
  }

  void _end(String reason) {
    if (_closed) return;
    _timer?.cancel();
    _session?.close();
    _session = null;
    value = RemoteInfo(phase: RemotePhase.ended, reason: reason);
  }

  void _send(int kind, [int code = 0, double x = 0, double y = 0]) {
    if (!_closed && value.phase == RemotePhase.active && value.canControl) {
      _session?.input(_generation, kind, code, x, y);
    }
  }

  @override
  void move(double x, double y) => _send(1, 0, x, y);
  @override
  void button(int button, bool down) => _send(down ? 2 : 3, button);
  @override
  void wheel(double dx, double dy) => _send(4, 0, dx, dy);
  @override
  void key(int usage, bool down) => _send(down ? 5 : 6, usage);
  @override
  void requestSas() => _send(7);
  @override
  void focusLost() => _send(0);

  Future<void> _disposeTexture(int id) async {
    try {
      await _channel.invokeMethod<void>('dispose', id);
    } on PlatformException {
      /* Engine shutdown may already have retired it. */
    } on MissingPluginException {
      /* The runner is already gone. */
    }
  }

  @override
  Future<void> close() async {
    if (_closed) return;
    _closed = true;
    _login?.clear();
    _login = null;
    _timer?.cancel();
    final session = _session;
    _session = null;
    try {
      await session?.shutdown();
    } finally {
      if (_texture >= 0) await _disposeTexture(_texture);
      await Future<void>.microtask(dispose);
    }
  }
}

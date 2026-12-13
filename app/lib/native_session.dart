// Thin length-delimited bindings matching core/crates/ffi/desk_ffi.h.
// The production bridge never maps pixel storage into the Dart heap.
import 'dart:convert';
import 'dart:ffi';
import 'dart:io';

import 'package:ffi/ffi.dart';

DynamicLibrary loadDesk() {
  final root = File(Platform.resolvedExecutable).parent;
  final path = switch (Platform.operatingSystem) {
    'macos' => '${root.parent.path}/Frameworks/libdesk_ffi.dylib',
    'windows' => '${root.path}\\desk_ffi.dll',
    'linux' => '${root.path}/lib/libdesk_ffi.so',
    _ => throw UnsupportedError('desktop platform required'),
  };
  return DynamicLibrary.open(path);
}

class NativeSession {
  NativeSession(this._lib, String origin, {bool rdp = false}) {
    final open = _lib
        .lookupFunction<
          Uint64 Function(Pointer<Uint8>, Uint32),
          int Function(Pointer<Uint8>, int)
        >(rdp ? 'desk_rdp_open' : 'desk_open');
    // Resolve everything before allocating a native session.
    _stop = _lib.lookupFunction<Void Function(Uint64), void Function(int)>(
      'desk_stop',
    );
    _close = _lib.lookupFunction<Void Function(Uint64), void Function(int)>(
      'desk_close',
    );
    _poll = _lib
        .lookupFunction<
          Int32 Function(Uint64, Pointer<Uint8>, Uint32),
          int Function(int, Pointer<Uint8>, int)
        >('desk_poll');
    _reply = _lib
        .lookupFunction<
          Int32 Function(Uint64, Uint64, Pointer<Uint8>, Uint32),
          int Function(int, int, Pointer<Uint8>, int)
        >('desk_reply');
    _input = _lib
        .lookupFunction<
          Int32 Function(Uint64, Uint64, Uint32, Uint32, Double, Double),
          int Function(int, int, int, int, double, double)
        >('desk_input');
    _id = _encoded(origin, open);
    if (_id == 0) throw const FormatException('Invalid server');
    _buffer = calloc<Uint8>(_limit);
  }
  final DynamicLibrary _lib;
  static const _limit = 4096;
  late final Pointer<Uint8> _buffer;
  late final void Function(int) _close, _stop;
  late final int Function(int, Pointer<Uint8>, int) _poll;
  late final int Function(int, int, Pointer<Uint8>, int) _reply;
  late final int Function(int, int, int, int, double, double) _input;
  int _id = 0;
  int get id => _id;

  int _encoded(String text, int Function(Pointer<Uint8>, int) call) {
    final bytes = utf8.encode(text);
    final p = calloc<Uint8>(bytes.length);
    final buffer = p.asTypedList(bytes.length);
    try {
      buffer.setAll(0, bytes);
      return call(p, bytes.length);
    } finally {
      buffer.fillRange(0, bytes.length, 0);
      bytes.fillRange(0, bytes.length, 0);
      calloc.free(p);
    }
  }

  Map<String, dynamic> poll() {
    if (_id == 0) throw StateError('closed');
    final n = _poll(_id, _buffer, _limit);
    if (n <= 0 || n > _limit) throw StateError('invalid session state');
    return jsonDecode(utf8.decode(_buffer.asTypedList(n)))
        as Map<String, dynamic>;
  }

  bool reply(int request, Map<String, dynamic> grant) =>
      _id != 0 &&
      _encoded(jsonEncode(grant), (p, n) => _reply(_id, request, p, n)) == 1;
  bool input(
    int generation,
    int kind, [
    int code = 0,
    double x = 0,
    double y = 0,
  ]) => _id != 0 && _input(_id, generation, kind, code, x, y) == 1;

  /// Allow the peer to receive Bye before a normal application exit.
  Future<void> shutdown() async {
    if (_id == 0) return;
    try {
      _stop(_id);
      final elapsed = Stopwatch()..start();
      while (_id != 0 && elapsed.elapsedMilliseconds < 1600) {
        if (poll()['phase'] == 'ended') break;
        await Future<void>.delayed(const Duration(milliseconds: 10));
      }
    } finally {
      close();
    }
  }

  void close() {
    if (_id == 0) return;
    _close(_id);
    _id = 0;
    calloc.free(_buffer);
  }
}

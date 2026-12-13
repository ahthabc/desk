import 'dart:async';
import 'dart:ffi';
import 'dart:io';

import 'package:desk_app/bridge.dart';
import 'package:desk_app/remote.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final path = Platform.environment['DESK_TEST_LIB'];
  const channel = MethodChannel('desk/texture');
  final calls = <String>[];
  setUp(() {
    calls.clear();
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(channel, (method) async {
          calls.add(method.method);
          if (method.method == 'create') {
            expect(method.arguments, isA<int>());
            return 42;
          }
          expect(method.arguments, 42);
          return null;
        });
  });

  test('maps connection errors without a native library', () async {
    final remote = NativeRemote(load: () => throw StateError('not bundled'));
    await remote.start('https://localhost', (_, _) async => {});
    expect(remote.value.phase, RemotePhase.ended);
    expect(remote.value.reason, 'CONNECT_FAILED');
    await remote.close();
    expect(calls, isEmpty);
  });

  test(
    'passes the public key once, retires a denied ticket and closes once',
    () async {
      final remote = NativeRemote(load: () => DynamicLibrary.open(path!));
      final done = Completer<void>();
      var issued = 0;
      remote.addListener(() {
        if (remote.value.phase == RemotePhase.ended) done.complete();
      });
      await remote.start('https://127.0.0.1', (key, previous) async {
        expect(key, matches(RegExp(r'^[0-9a-f]{64}$')));
        expect(previous, isEmpty);
        issued++;
        return {'error': 'REVOKED'};
      });
      await done.future.timeout(const Duration(seconds: 5));
      expect(issued, 1);
      expect(remote.value.reason, 'REVOKED');
      await remote.close();
      await remote.close();
      expect(calls, ['create', 'dispose']);
    },
    skip: path == null
        ? 'run make test-client with the compiled library'
        : false,
  );

  test(
    'closing during issuance discards the late result',
    () async {
      final remote = NativeRemote(load: () => DynamicLibrary.open(path!));
      final ticket = Completer<Map<String, dynamic>>();
      final requested = Completer<void>();
      await remote.start('https://127.0.0.1', (key, previous) {
        requested.complete();
        return ticket.future;
      });
      await requested.future.timeout(const Duration(seconds: 5));
      await remote.close();
      ticket.complete({'error': 'DEVICE_OFFLINE'});
      await Future<void>.delayed(const Duration(milliseconds: 40));
      expect(calls, ['create', 'dispose']);
    },
    skip: path == null
        ? 'run make test-client with the compiled library'
        : false,
  );
}

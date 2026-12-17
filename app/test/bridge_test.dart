import 'dart:async';
import 'dart:convert';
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

  test(
    'embedded RDP clears its one-use login and never requests a Desk ticket',
    () async {
      final server = await ServerSocket.bind(InternetAddress.loopbackIPv4, 0);
      addTearDown(server.close);
      final accepted = server.first;
      final options = <String, dynamic>{
        'host': '127.0.0.1:${server.port}',
        'username': 'test',
        'password': 'test-only',
      };
      final remote = NativeRemote.windows(
        options,
        load: () => DynamicLibrary.open(path!),
      );
      await remote.start('', (_, _) async => fail('unexpected Desk ticket'));
      addTearDown(remote.close);
      expect(options, isEmpty);
      final socket = await accepted.timeout(const Duration(seconds: 4));
      addTearDown(socket.destroy);
      final data = await socket.first.timeout(const Duration(seconds: 4));
      expect(data.first, 3); // TPKT
      expect(String.fromCharCodes(data), isNot(contains('test-only')));
      expect(calls, ['create']);
      await remote.close();
      expect(calls, ['create', 'dispose']);
    },
    skip: path == null
        ? 'run make test-client with the compiled library'
        : false,
  );

  test('maps connection errors without a native library', () async {
    final remote = NativeRemote(load: () => throw StateError('not bundled'));
    await remote.start('https://localhost', (_, _) async => {});
    expect(remote.value.phase, RemotePhase.ended);
    expect(remote.value.reason, 'CONNECT_FAILED');
    await remote.close();
    expect(calls, isEmpty);
  });

  // The controller library is the only way to trust a CA on the signaling
  // connection. What would be handed to it is checked at the seam.
  Future<(List<String>, List<Uint8List?>)> connect(
    Future<Uint8List?> Function(String origin) caFor,
  ) async {
    final asked = <String>[], given = <Uint8List?>[];
    final remote = NativeRemote(
      // The library is loaded before anything is asked of it; no entry
      // point of it is used here.
      load: DynamicLibrary.process,
      caFor: (origin) async {
        asked.add(origin);
        return caFor(origin);
      },
      open: (lib, origin, ca) {
        given.add(ca);
        throw StateError('no controller library in this test');
      },
    );
    await remote.start(
      'https://desk.example:8443',
      (_, _) async => fail('no ticket is asked for here'),
    );
    // No session, so no texture either.
    expect(remote.value.reason, 'CONNECT_FAILED');
    await remote.close();
    expect(calls, isEmpty);
    return (asked, given);
  }

  test('the session opens with the CA chosen for its server', () async {
    const pem =
        '-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n';
    final (asked, given) = await connect((_) async => utf8.encode(pem));
    // Asked about the server of this session, and nothing else.
    expect(asked, ['https://desk.example:8443']);
    expect(given, hasLength(1));
    expect(given.single, utf8.encode(pem));
  });

  test('without a CA to use, the session opens on the system trust', () async {
    // No CA chosen for the server; and one that cannot be read.
    for (final caFor in [
      (String _) async => null,
      (String _) async => throw PlatformException(code: 'unreadable'),
    ]) {
      final (asked, given) = await connect(caFor);
      expect(asked, hasLength(1));
      expect(given, [null]);
    }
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

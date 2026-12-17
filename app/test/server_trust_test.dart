// Real sockets on purpose: whether a private CA is trusted is decided by a TLS
// handshake, not by anything the app can fake.
import 'dart:convert';
import 'dart:ffi';
import 'dart:io';

import 'package:desk_app/desk_session.dart';
import 'package:desk_app/server_trust.dart';
import 'package:flutter/services.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_secure_storage_platform_interface/flutter_secure_storage_platform_interface.dart';
import 'package:flutter_secure_storage_windows/flutter_secure_storage_windows.dart';
import 'package:flutter_test/flutter_test.dart';

import 'certificates.dart';

class _RealSockets extends AutomatedTestWidgetsFlutterBinding {
  @override
  bool get overrideHttpClient => false;
}

/// The CA as a file with Unix line endings holds it.
final pem = testCa.replaceAll('\r\n', '\n');
final ca = ServerCa('ca.pem', Uint8List.fromList(utf8.encode(pem)));
const origin = 'https://desk.example:8443', other = 'https://other.example';

/// A loopback HTTPS server with the test leaf. It refuses every sign-in and
/// counts the requests that reached it.
Future<(HttpServer, String, List<String>)> serve() async {
  final context = SecurityContext()
    ..useCertificateChainBytes(utf8.encode(testLeaf))
    ..usePrivateKeyBytes(utf8.encode(testLeafKey));
  final server = await HttpServer.bindSecure(
    InternetAddress.loopbackIPv4,
    0,
    context,
  );
  final seen = <String>[];
  server.listen((request) async {
    seen.add('${request.method} ${request.uri.path}');
    request.response
      ..statusCode = 401
      ..headers.contentType = ContentType.json
      ..write(
        jsonEncode({'code': 401, 'message': 'bad credentials', 'data': null}),
      );
    await request.response.close();
  });
  return (server, 'https://127.0.0.1:${server.port}', seen);
}

void main() {
  _RealSockets();
  setUp(() => FlutterSecureStorage.setMockInitialValues({}));

  group('a CA file', () {
    test('is PEM whatever its line endings or byte order mark', () {
      final windows = utf8.encode(pem.replaceAll('\n', '\r\n'));
      final read = ServerCa.fromFile('ca.pem', [0xEF, 0xBB, 0xBF, ...windows]);
      expect(utf8.decode(read.pem), pem);
      expect(read.name, 'ca.pem');
    });

    test('may be DER, the usual form of a .cer file', () {
      final der = base64Decode(
        pem.replaceAll(RegExp(r'-----[A-Z ]+-----|\s'), ''),
      );
      final read = ServerCa.fromFile('ca.cer', der);
      final body = utf8
          .decode(read.pem)
          .replaceAll(RegExp(r'-----[A-Z ]+-----|\s'), '');
      expect(base64Decode(body), der);
    });

    test('has to hold a certificate, and not too much of it', () {
      for (final (name, bytes) in [
        ('ca.pem', <int>[]),
        ('notes.txt', utf8.encode('this is not a certificate')),
        (
          'big.pem',
          utf8.encode(
            '-----BEGIN CERTIFICATE-----\n${'A' * 9000}\n-----END CERTIFICATE-----',
          ),
        ),
      ]) {
        expect(
          () => ServerCa.fromFile(name, bytes),
          throwsA(
            isA<DeskError>().having((e) => e.message, 'message', isNotEmpty),
          ),
          reason: name,
        );
      }
    });
  });

  group('chosen CAs', () {
    test('belong to one server each and survive a reload', () async {
      final trust = ServerTrust(ServerTrust.standardProfile);
      final before = ServerTrust.revision;
      await trust.set('https://a.example:8443', ca);
      await trust.set('https://b.example', ca);
      // Nothing was chosen for this server, and a session can tell that it changed.
      expect(await trust.caFor('https://c.example'), isNull);
      expect(ServerTrust.revision, before + 2);
      final reloaded = await ServerTrust(ServerTrust.standardProfile).load();
      expect(
        reloaded.keys,
        unorderedEquals(['https://a.example:8443', 'https://b.example']),
      );
      expect(utf8.decode(reloaded['https://a.example:8443']!.pem), pem);
      expect(utf8.decode(reloaded['https://b.example']!.pem), pem);
      expect(reloaded['https://b.example']!.name, 'ca.pem');

      await trust.remove('https://a.example:8443');
      expect(await trust.caFor('https://a.example:8443'), isNull);
      expect(await trust.caFor('https://b.example'), isNotNull);
      expect(ServerTrust.revision, before + 3);
      // Removing what was never there is not a change.
      await trust.remove('https://c.example');
      expect(ServerTrust.revision, before + 3);
    });

    test('of test builds never reach the app', () async {
      await ServerTrust('${ServerTrust.standardProfile}.tls-test')
          .set('https://a.example', ca);
      expect(await ServerTrust(ServerTrust.standardProfile).load(), isEmpty);
      expect(await ServerTrust.standardCa('https://a.example'), isNull);
    });

    test('cover at most eight servers, the oldest giving way', () async {
      final trust = ServerTrust(ServerTrust.standardProfile);
      for (var i = 0; i < 9; i++) {
        await trust.set('https://s$i.example', ca);
      }
      final kept = (await trust.load()).keys.toList();
      expect(kept, hasLength(8));
      expect(kept, isNot(contains('https://s0.example')));
      expect(kept.last, 'https://s8.example');
    });

    test('are none when the saved record is unreadable', () async {
      FlutterSecureStorage.setMockInitialValues({
        'desk.desktop.account.v1.trust': '{not json',
      });
      expect(await ServerTrust(ServerTrust.standardProfile).load(), isEmpty);
      FlutterSecureStorage.setMockInitialValues({
        'desk.desktop.account.v1.trust': jsonEncode({
          'https://a.example': {'ca': 'not base64!'},
          'https://b.example': 'a string',
        }),
      });
      expect(await ServerTrust(ServerTrust.standardProfile).load(), isEmpty);
    });
  });

  group('a server with a private CA', () {
    late HttpServer server;
    late String origin;
    late List<String> seen;
    setUp(() async {
      (server, origin, seen) = await serve();
    });
    tearDown(() => server.close(force: true));

    test('is reached only with its CA, or not at all', () async {
      expect(await probeServer(origin, null), Probe.untrusted);
      expect(await probeServer(origin, ca.pem), Probe.trusted);
      expect(seen, ['HEAD /']);
      // Nothing listens here; that is not a certificate problem.
      expect(
        await probeServer('https://127.0.0.1:1', ca.pem),
        Probe.unreachable,
      );
    });

    test('takes sign-in only once its CA is chosen for it', () async {
      final account = DeskSession();
      addTearDown(account.dispose);
      final refused = throwsA(
        isA<DeskError>().having(
          (e) => e.message,
          'message',
          contains('请在连接设置中选择 CA 证书'),
        ),
      );
      await expectLater(account.login(origin, 'sam', 'pw'), refused);
      // A CA chosen for another server says nothing about this one.
      await ServerTrust(ServerTrust.standardProfile)
          .set('https://other.example:8443', ca);
      await expectLater(account.login(origin, 'sam', 'pw'), refused);
      expect(seen, isEmpty);
      expect(await account.caFor(origin), isNull);

      await ServerTrust(ServerTrust.standardProfile).set(origin, ca);
      expect(await account.caFor(origin), ca.pem);
      // The server is reached now; what it answers is its own business.
      await expectLater(
        account.login(origin, 'sam', 'pw'),
        throwsA(
          isA<DeskError>().having((e) => e.message, 'message', '登录凭据无效或已过期'),
        ),
      );
      expect(seen, ['POST /api/auth/login']);
      // With the CA withdrawn the server is a stranger again.
      await ServerTrust(ServerTrust.standardProfile).remove(origin);
      await expectLater(account.login(origin, 'sam', 'pw'), refused);
      expect(seen, hasLength(1));
    });
  });

  group('a typed path', () {
    test('finds the certificate too, quotes and all', () async {
      final read = <String>[];
      Future<List<int>> reader(String path) async {
        read.add(path);
        return utf8.encode(pem);
      }

      final found = (await ServerTrust.fromPath(
        ' "C:\\cert\\ca.crt" ',
        read: reader,
      ))!;
      // Without the spaces around it, or the quotes Explorer adds.
      expect(read, [r'C:\cert\ca.crt']);
      expect(found.name, 'ca.crt');
      expect(utf8.decode(found.pem), pem);
      final another = (await ServerTrust.fromPath(
        'C:/cert/other.cer',
        read: reader,
      ))!;
      expect(another.name, 'other.cer');
      // Nothing typed is nothing asked for.
      expect(await ServerTrust.fromPath('   ', read: reader), isNull);
      expect(read, hasLength(2));
    });

    test('that cannot be read is refused in so many words', () async {
      final refused = throwsA(
        isA<DeskError>().having((e) => e.message, 'message', '读不到这个文件，请检查路径'),
      );
      await expectLater(
        ServerTrust.fromPath(
          r'C:\no-such-dir\ca.crt',
          read: (_) async => throw const FileSystemException('gone'),
        ),
        refused,
      );
      // And a file that really is not there.
      await expectLater(
        ServerTrust.fromPath(r'C:\no-such-dir\ca.crt'),
        refused,
      );
    });
  });

  group('why something failed', () {
    test('is named for the two ways a client can be incomplete', () {
      expect(
        failureReason(
          MissingPluginException(
            'No implementation found for method openFile on channel '
            'plugins.flutter.io/file_selector',
          ),
        ),
        startsWith('文件选择组件没有加载，这份客户端不完整，请重新安装'),
      );
      expect(
        failureReason(MissingPluginException('another plugin')),
        startsWith('系统组件没有加载'),
      );
      expect(
        failureReason(
          PlatformException(
            code: 'System error',
            message: 'Could not show dialog',
            details: 42,
          ),
        ),
        'Could not show dialog（42）',
      );
      expect(failureReason(PlatformException(code: 'only-code')), 'only-code');
      expect(
        failureReason(
          const FileSystemException('x', r'C:\a', OSError('denied', 5)),
        ),
        '读不到文件：denied',
      );
      expect(failureReason(ArgumentError('bad')), 'bad');
      expect(failureReason(StateError('odd')), contains('odd'));
    });
  });

  // The real Windows store, through the implementation the app runs: DPAPI
  // and a file, in a temporary directory. The in-memory store of every other
  // test cannot tell what that one does with a certificate's size of value.
  group('the real Windows store', () {
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    late Directory dir;

    setUp(() {
      dir = Directory.systemTemp.createTempSync('desk-trust-');
      messenger.setMockMethodCallHandler(
        const MethodChannel('plugins.flutter.io/path_provider'),
        (_) async => dir.path,
      );
      // What the implementation still asks of the older native store.
      messenger.setMockMethodCallHandler(
        const MethodChannel('plugins.it_nomads.com/flutter_secure_storage'),
        (_) async => null,
      );
      FlutterSecureStoragePlatform.instance = FlutterSecureStorageWindows();
    });
    tearDown(() {
      messenger.setMockMethodCallHandler(
        const MethodChannel('plugins.flutter.io/path_provider'),
        null,
      );
      messenger.setMockMethodCallHandler(
        const MethodChannel('plugins.it_nomads.com/flutter_secure_storage'),
        null,
      );
      dir.deleteSync(recursive: true);
    });

    test(
      'keeps a certificate of a kilobyte for its server and no other',
      () async {
        final trust = ServerTrust('desk.probe.v1');
        // As the real ones are: about a kilobyte of PEM.
        final big = ServerCa('ca.crt', Uint8List(1500)..fillRange(0, 1500, 65));
        await trust.set(origin, big);
        await trust.set(other, ca);
        final loaded = await ServerTrust('desk.probe.v1').load();
        expect(loaded.keys, unorderedEquals([origin, other]));
        expect(loaded[origin]!.pem, big.pem);
        expect(utf8.decode(loaded[other]!.pem), pem);
        expect(
          await ServerTrust('desk.probe.v1').caFor('https://c.example'),
          isNull,
        );
        expect(
          File('${dir.path}\\flutter_secure_storage.dat').existsSync(),
          isTrue,
        );
        await trust.remove(origin);
        expect((await trust.load()).keys, [other]);
      },
    );
  }, skip: !Platform.isWindows);

  // Opt in with the controller library of a build, as the bridge tests do.
  group('the controller library', () {
    final library = Platform.environment['DESK_TEST_LIB'];
    DynamicLibrary load() => DynamicLibrary.open(library!);

    test(
      'describes the certificate for the user to compare',
      () {
        final info = describeCa(ca.pem, load: load);
        expect(info, hasLength(1));
        expect(
          info.single.sha256,
          matches(RegExp(r'^([0-9A-F]{2}:){31}[0-9A-F]{2}$')),
        );
        expect(info.single.subject, 'CN=Desk Test CA');
        expect(info.single.issuer, 'CN=Desk Test CA');
        expect(info.single.expires, startsWith('2036-'));
        expect(info.single.short, hasLength(lessThan(40)));
        // A block that is not a certificate describes nothing.
        expect(
          describeCa(
            utf8.encode(
              '-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n',
            ),
            load: load,
          ),
          isEmpty,
        );
      },
      skip: library == null
          ? 'run make test-client with the compiled library'
          : false,
    );
  });
}

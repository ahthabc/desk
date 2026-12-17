import 'dart:async';
import 'dart:collection';
import 'dart:convert';

import 'package:desk_app/desk_session.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';

import 'fixtures.dart';

class _FailingStorage extends MapView<String, String> {
  _FailingStorage() : super({});
  bool failWrite = false, failDelete = false;

  @override
  void operator []=(String key, String value) {
    if (failWrite) throw Exception('write failed');
    super[key] = value;
  }

  @override
  String? remove(Object? key) {
    if (failDelete) throw Exception('delete failed');
    return super.remove(key);
  }
}

void main() {
  setUp(freshStorage);
  group('portable test profile', () {
    const key = 'desk.desktop.account.v1.tls-test';
    const standard = 'desk.desktop.account.v1';
    const legacy = ['4826bb6', '0e61b84', '1c5f42c'];
    String saved(String? token) =>
        jsonEncode({'origin': origin, 'username': 'sam', 'refresh': ?token});
    DeskSession open(Future<http.Response> Function(http.Request) handler) =>
        DeskSession(client: MockClient(handler), testProfile: true);

    for (final version in legacy) {
      test(
        'upgrades $version, rotates and reopens without a password',
        () async {
          final storage = {
            standard: saved('standard'),
            '$key.$version': saved('refresh-1'),
          };
          FlutterSecureStorage.setMockInitialValues(storage);
          for (var turn = 1; turn <= 2; turn++) {
            final account = open((r) async {
              expect(r.url.origin, origin);
              expect(r.url.path, '/api/auth/refresh');
              expect(payload(r)['refreshToken'], 'refresh-$turn');
              return reply({
                'accessToken': 'access-$turn',
                'refreshToken': 'refresh-${turn + 1}',
              });
            });
            await account.restore();
            expect(account.signedIn, isTrue);
            expect(storage[key], contains('refresh-${turn + 1}'));
            expect(storage[standard], saved('standard'));
            account.dispose();
          }
        },
      );
    }

    test(
      'never imports a standard login or exposes a test login to standard',
      () async {
        FlutterSecureStorage.setMockInitialValues({
          standard: saved('standard'),
        });
        final testApp = open((_) async => fail('used standard token'));
        await testApp.restore();
        expect(testApp.signedIn, isFalse);
        FlutterSecureStorage.setMockInitialValues({key: saved('test')});
        final app = session((_) async => fail('used test token'));
        await app.restore();
        expect(app.signedIn, isFalse);
      },
    );

    test('an explicit logout in the most recent version wins', () async {
      FlutterSecureStorage.setMockInitialValues({
        '$key.4826bb6': saved(null),
        '$key.0e61b84': saved('older'),
      });
      final app = open((_) async => fail('revived an older login'));
      await app.restore();
      expect(app.username, 'sam');
      expect(app.signedIn, isFalse);
    });

    for (final revoked in [false, true]) {
      test(
        'logout or rejection blocks all older logins (revoked=$revoked)',
        () async {
          FlutterSecureStorage.setMockInitialValues({
            '$key.4826bb6': saved('latest'),
            '$key.1c5f42c': saved('older'),
          });
          final account = open((r) async {
            if (r.url.path == '/api/auth/logout') return reply(null);
            expect(payload(r)['refreshToken'], 'latest');
            return revoked ? reply(null, status: 401) : reply(rotated);
          });
          if (revoked) {
            await expectLater(account.restore(), throwsA(isA<DeskError>()));
          } else {
            await account.restore();
            await account.logout();
          }
          final reopened = open((_) async => fail('revived an older login'));
          await reopened.restore();
          expect(reopened.signedIn, isFalse);
        },
      );
    }
  });

  testWidgets('normal login resumes after a temporary startup outage', (
    tester,
  ) async {
    await session((_) async => reply(tokens)).login(origin, 'sam', 'pw');
    final paths = <String>[];
    final account = session((r) async {
      paths.add(r.url.path);
      return paths.length == 1 ? reply(null, status: 503) : reply(rotated);
    });
    await expectLater(account.restore(), throwsA(isA<DeskError>()));
    await tester.pump(const Duration(seconds: 16));
    expect(account.signedIn, isTrue);
    expect(paths, ['/api/auth/refresh', '/api/auth/refresh']);
    account.dispose();
  });

  test(
    'accepts only an HTTPS origin without credentials, path, query or fragment',
    () {
      expect(serverOrigin(' https://DESK.example:8443/ '), origin);
      expect(serverOrigin('https://[::1]:9000'), 'https://[::1]:9000');
      for (final bad in [
        '',
        'http://desk.example',
        'https://u:p@desk',
        'https://desk/path',
        'https://desk?secret=x',
        'https://desk#user',
        'https://desk:99999',
        'https://desk:0',
        'https://desk\\@other',
        'https://desk/%2e%2e',
        'https://desk .test',
      ]) {
        expect(() => serverOrigin(bad), throwsA(isA<DeskError>()), reason: bad);
      }
    },
  );
  test(
    'desktop login and token-bearing calls never follow redirects',
    () async {
      final account = session((r) async {
        expect(r.followRedirects, isFalse);
        if (r.url.path == '/api/auth/login') {
          expect(payload(r), {
            'client': 'desktop',
            'username': 'sam',
            'password': ' p ',
          });
          return reply(tokens);
        }
        expect(r.headers['Authorization'], 'Bearer access-1');
        return http.Response(
          '',
          307,
          headers: {'location': 'https://elsewhere.example'},
        );
      });
      await account.login(origin, 'Sam', ' p ');
      await expectLater(account.devices(), throwsA(isA<DeskError>()));
      expect(account.signedIn, isTrue);
    },
  );
  test(
    'setup challenge rotates before activation, saves only refresh credentials',
    () async {
      final account = session((r) async {
        switch (r.url.path) {
          case '/api/auth/login':
            return reply({'step': 'setup', 'challengeToken': 't1'});
          case '/api/auth/totp/setup':
            expect(payload(r), {'challengeToken': 't1'});
            return reply({
              'challengeToken': 't2',
              'secret': 'ABCDEF',
              'uri': 'otpauth://totp/Desk:sam?secret=ABCDEF',
            });
          case '/api/auth/totp/activate':
            expect(payload(r), {'challengeToken': 't2', 'code': '012345'});
            return reply(tokens);
          default:
            fail('unexpected route');
        }
      });
      await account.login(origin, 'sam', 'pw');
      expect(account.challenge!.secret, 'ABCDEF');
      expect(account.signedIn, isFalse);
      await account.verify('012345');
      expect(account.challenge, isNull);
      expect(account.signedIn, isTrue);
      final stored =
          (await const FlutterSecureStorage().readAll()).values.single;
      expect(stored, contains('refresh-1'));
      for (final secret in ['access-1', 'ABCDEF', 'pw', '012345']) {
        expect(stored, isNot(contains(secret)));
      }
    },
  );
  test(
    'failed TOTP consumes the challenge and forces fresh password login',
    () async {
      final account = session((r) async {
        if (r.url.path == '/api/auth/login') {
          return reply({'step': 'totp', 'challengeToken': 'pending'});
        }
        expect(r.url.path, '/api/auth/login/totp');
        expect(payload(r), {'challengeToken': 'pending', 'code': '123456'});
        return reply(null, status: 401);
      });
      await account.login(origin, 'sam', 'pw');
      await expectLater(account.verify('123456'), throwsA(isA<DeskError>()));
      expect(account.challenge, isNull);
      expect(account.signedIn, isFalse);
    },
  );
  test('restores and rotates against saved origin, logs out before switching servers', () async {
    await session((r) async => reply(tokens)).login(origin, 'sam', 'pw');
    final restored = session((r) async {
      expect(r.url.origin, origin);
      if (r.url.path == '/api/auth/refresh') {
        expect(payload(r), {'client': 'desktop', 'refreshToken': 'refresh-1'});
        return reply(rotated);
      }
      expect(r.url.path, '/api/auth/logout');
      expect(payload(r), {'client': 'desktop', 'refreshToken': 'refresh-2'});
      return reply(null);
    });
    await restored.restore();
    expect(restored.signedIn, isTrue);
    await restored.logout(nextOrigin: 'https://new.example');
    final reopened = session(
      (r) async => fail('credential reused after logout'),
    );
    await reopened.restore();
    expect(reopened.signedIn, isFalse);
    expect(reopened.origin, 'https://new.example');
  });
  test(
    'loads every authorized page and rejects unexpected permission levels',
    () async {
      final account = session((r) async {
        if (r.url.path == '/api/auth/login') return reply(tokens);
        expect(r.url.path, '/api/client/devices');
        expect(r.url.queryParameters['pageSize'], '100');
        return r.url.queryParameters['page'] == '1'
            ? reply({
                'items': List.generate(100, (i) => {...mac, 'id': '$i'}),
                'total': 102,
              })
            : reply({
                'items': [
                  linux,
                  {...mac, 'permission': 'admin'},
                ],
                'total': 102,
              });
      });
      await account.login(origin, 'sam', 'pw');
      final list = await account.devices();
      expect(list.length, 101);
      expect(list.singleWhere((d) => d.name == 'Server').control, isFalse);
    },
  );
  test('concurrent listing and reconnect share rotation and return the renewed access token', () async {
    int refreshes = 0;
    final account = session((r) async {
      if (r.url.path == '/api/auth/login') return reply(tokens);
      if (r.url.path == '/api/auth/refresh') {
        refreshes++;
        await Future<void>.delayed(Duration.zero);
        return reply(rotated);
      }
      if (r.headers['Authorization'] == 'Bearer access-1') {
        return reply(null, status: 401);
      }
      expect(r.headers['Authorization'], 'Bearer access-2');
      if (r.url.path == '/api/client/devices') {
        return reply({
          'items': [mac],
          'total': 1,
        });
      }
      expect(r.url.path, '/api/client/sessions');
      expect(payload(r), {
        'deviceId': linux['id'],
        'permission': 'view',
        'controllerPubkey': 'abc',
        'reconnectOf': 'old',
      });
      return reply(ticket);
    });
    await account.login(origin, 'sam', 'pw');
    final devices = account.devices();
    final result = await account.issue(Device.fromJson(linux), 'abc', 'old');
    expect(result, {...ticket, 'accessToken': 'access-2'});
    expect((await devices).single.name, 'Studio');
    expect(refreshes, 1);
  });
  test(
    'reads a device log as lines of text and explains each refusal',
    () async {
      Object? data = {
        'lines': ['2026-12-17 02:14:00.000 UTC first', 'second'],
      };
      var status = 200;
      final account = session((r) async {
        if (r.url.path == '/api/auth/login') return reply(tokens);
        expect(r.method, 'POST');
        expect(r.url.path, '/api/client/devices/${mac['id']}/log');
        expect(r.headers['Authorization'], 'Bearer access-1');
        return reply(status == 200 ? data : null, status: status);
      });
      await account.login(origin, 'sam', 'pw');
      final device = Device.fromJson({...mac, 'serviceLog': true});
      expect(device.serviceLog, isTrue);
      expect(Device.fromJson(mac).serviceLog, isFalse);
      expect(await account.deviceLog(device), [
        '2026-12-17 02:14:00.000 UTC first',
        'second',
      ]);
      data = {'lines': <String>[]};
      expect(await account.deviceLog(device), isEmpty);
      // Anything but a short list of strings is no log.
      for (final bad in [
        null,
        {'lines': 'text'},
        {
          'lines': ['ok', 7],
        },
        {'lines': List.filled(201, 'x')},
      ]) {
        data = bad;
        await expectLater(account.deviceLog(device), throwsA(isA<DeskError>()));
      }
      for (final (code, message) in [
        (403, '需要该设备的完全控制权限'),
        (409, '设备不在线，或被控端版本不支持调阅日志'),
        (429, '该设备正在调阅日志，请稍后再试'),
        (504, '设备未在限定时间内应答'),
      ]) {
        status = code;
        await expectLater(
          account.deviceLog(device),
          throwsA(
            isA<DeskError>().having((e) => e.message, 'message', message),
          ),
        );
      }
    },
  );
  test(
    'ticket failures preserve server reason without exposing credentials',
    () async {
      final account = session(
        (r) async => r.url.path == '/api/auth/login'
            ? reply(tokens)
            : reply(null, status: 409, message: 'DEVICE_OFFLINE'),
      );
      await account.login(origin, 'sam', 'pw');
      expect(await account.issue(Device.fromJson(mac), 'abc', ''), {
        'error': 'DEVICE_OFFLINE',
      });
    },
  );
  test(
    'renew before issuing a ticket near the 15 minute access expiry',
    () async {
      var now = DateTime.utc(2026);
      var rotations = 0;
      final account = DeskSession(
        now: () => now,
        client: MockClient((r) async {
          if (r.url.path == '/api/auth/login') return reply(tokens);
          if (r.url.path == '/api/auth/refresh') {
            rotations++;
            expect(payload(r)['refreshToken'], 'refresh-1');
            return reply(rotated);
          }
          expect(r.url.path, '/api/client/sessions');
          expect(r.headers['Authorization'], 'Bearer access-${rotations + 1}');
          return reply(ticket);
        }),
      );
      await account.login(origin, 'sam', 'pw');
      final device = Device.fromJson(mac);
      now = now.add(const Duration(minutes: 13, seconds: 59));
      expect(
        (await account.issue(device, 'key', ''))['accessToken'],
        'access-1',
      );
      now = now.add(const Duration(seconds: 1));
      final grants = await Future.wait([
        account.issue(device, 'key', 'original'),
        account.issue(device, 'key2', ''),
      ]);
      for (final grant in grants) {
        expect(grant['accessToken'], 'access-2');
      }
      expect(
        (await account.issue(device, 'key3', ''))['accessToken'],
        'access-2',
      );
      expect(rotations, 1);
    },
  );

  test('logout during proactive renewal prevents ticket issuance', () async {
    var now = DateTime.utc(2026);
    final result = Completer<http.Response>();
    final account = DeskSession(
      now: () => now,
      client: MockClient((r) async {
        if (r.url.path == '/api/auth/login') return reply(tokens);
        if (r.url.path == '/api/auth/refresh') return result.future;
        expect(r.url.path, '/api/auth/logout');
        expect(payload(r)['refreshToken'], 'refresh-2');
        return reply(null);
      }),
    );
    await account.login(origin, 'sam', 'pw');
    now = now.add(const Duration(minutes: 14));
    final grant = account.issue(Device.fromJson(mac), 'key', '');
    final exit = account.logout();
    result.complete(reply(rotated));
    await exit;
    expect(await grant, {'error': 'CONNECT_FAILED'});
    expect(account.signedIn, isFalse);
  });
  test(
    'rejected refresh removes stored session with no infinite retry',
    () async {
      final account = session(
        (r) async => r.url.path == '/api/auth/login'
            ? reply(tokens)
            : reply(null, status: 401),
      );
      await account.login(origin, 'sam', 'pw');
      await expectLater(account.devices(), throwsA(isA<DeskError>()));
      expect(account.signedIn, isFalse);
      final reopened = session(
        (r) async => fail('reused rejected refresh token'),
      );
      await reopened.restore();
      expect(reopened.signedIn, isFalse);
    },
  );
  test('logout racing a delayed refresh revokes its replacement', () async {
    final rotating = Completer<void>();
    final result = Completer<http.Response>();
    String? revoked;
    final account = session((r) async {
      if (r.url.path == '/api/auth/login') return reply(tokens);
      if (r.url.path == '/api/auth/refresh') {
        rotating.complete();
        return result.future;
      }
      if (r.url.path == '/api/auth/logout') {
        revoked = payload(r)['refreshToken'];
        return reply(null);
      }
      return reply(null, status: 401);
    });
    await account.login(origin, 'sam', 'pw');
    final listing = expectLater(account.devices(), throwsA(isA<DeskError>()));
    await rotating.future;
    final exit = account.logout();
    result.complete(reply(rotated));
    await Future.wait([listing, exit]);
    expect(revoked, 'refresh-2');
    expect(account.signedIn, isFalse);
  });

  test('overlapping logout attempts wait for the same server switch', () async {
    final pending = Completer<http.Response>();
    var calls = 0;
    final account = session((r) async {
      if (r.url.path == '/api/auth/login') return reply(tokens);
      expect(r.url.path, '/api/auth/logout');
      calls++;
      return pending.future;
    });
    await account.login(origin, 'sam', 'pw');
    final first = account.logout(nextOrigin: 'https://new.example');
    final second = account.logout(nextOrigin: 'https://late.example');
    await Future<void>.delayed(Duration.zero);
    pending.complete(reply(null));
    await Future.wait([first, second]);
    expect(calls, 1);
    expect(account.origin, 'https://new.example');
    await account.login(account.origin, 'other', 'pw');
    expect(account.signedIn, isTrue);
  });

  for (final failDelete in [false, true]) {
    test(
      'offline logout with failed write and failDelete=$failDelete',
      () async {
        final storage = _FailingStorage();
        FlutterSecureStorage.setMockInitialValues(storage);
        final account = session(
          (r) async => r.url.path == '/api/auth/login'
              ? reply(tokens)
              : reply(null, status: 503),
        );
        await account.login(origin, 'sam', 'pw');
        expect(storage.values.single, contains('refresh-1'));
        storage.failWrite = true;
        storage.failDelete = failDelete;
        await account.logout();
        expect(account.signedIn, isFalse);
        expect(account.warning, contains('无法确认服务器'));
        if (failDelete) {
          expect(account.warning, contains('重新启动后可能自动登录'));
        } else {
          expect(storage, isEmpty);
          await session((_) async => fail('stale token reused')).restore();
        }
      },
    );
  }

  test(
    'a failed restore cannot leave a refresh token bound to another server',
    () async {
      await session((r) async => reply(tokens)).login(origin, 'sam', 'pw');
      final calls = <String>[];
      final account = session((r) async {
        if (r.url.path == '/api/auth/refresh') return reply(null, status: 503);
        if (r.url.path == '/api/auth/login') return reply(null, status: 401);
        calls.add(r.url.origin);
        return reply(null);
      });
      await expectLater(account.restore(), throwsA(isA<DeskError>()));
      await expectLater(
        account.login('https://other.example', 'sam', 'pw'),
        throwsA(isA<DeskError>()),
      );
      await account.logout();
      expect(calls, isNot(contains('https://other.example')));
    },
  );
}

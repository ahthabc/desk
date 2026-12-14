import 'dart:async';

import 'package:desk_app/desk_app.dart';
import 'package:desk_app/desk_session.dart';
import 'package:desk_app/remote.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:qr_flutter/qr_flutter.dart';

import 'fixtures.dart';
import 'remote_test.dart' show FakeRemote;

class _SelectingRemote extends FakeRemote {
  @override
  Future<void> start(String origin, IssueTicket issue) async {
    await issue('controller', '');
    await issue('controller', 'original');
  }
}

void main() {
  setUp(freshStorage);
  Future<void> open(
    WidgetTester tester,
    DeskSession account, {
    Remote Function()? create,
  }) async {
    await tester.pumpWidget(
      DeskApp(account: account, createRemote: create ?? FakeRemote.new),
    );
    await tester.pumpAndSettle();
    await tester.enterText(find.byType(TextField).at(0), origin);
    await tester.enterText(find.byType(TextField).at(1), 'sam');
    await tester.enterText(find.byType(TextField).at(2), 'password');
    await tester.tap(find.text('登录'));
    await tester.pumpAndSettle();
  }

  testWidgets('inactive device opens embedded login from both entry points', (
    tester,
  ) async {
    final account = session((r) async {
      if (r.url.path == '/api/auth/login') return reply(tokens);
      if (r.url.path != '/api/client/devices') fail('unexpected session');
      return reply({
        'items': [
          {...mac, 'os': 'windows', 'windowsDesktopState': 'inactive'},
        ],
        'total': 1,
      });
    });
    await open(tester, account);
    await tester.tap(find.text('连接'));
    await tester.pumpAndSettle();
    expect(find.textContaining('RDP 已断开'), findsOneWidget);
    await tester.tap(find.text('使用独立 RDP 登录'));
    await tester.pumpAndSettle();
    expect(find.text('RDP 地址'), findsOneWidget);
    await tester.tap(find.byType(BackButton));
    await tester.pumpAndSettle();
    await tester.tap(find.byTooltip('独立 RDP 登录'));
    await tester.pumpAndSettle();
    expect(find.text('Windows 登录画面'), findsOneWidget);
    await tester.pumpWidget(const SizedBox());
  });

  for (final reason in [
    'DESKTOP_UNAVAILABLE',
    'NO_ACTIVE_SESSION',
    'LOCAL_SESSION_CHANGED',
  ]) {
    testWidgets(
      'Windows recovery closes the old session before login: $reason',
      (tester) async {
        final paused = reason == 'DESKTOP_UNAVAILABLE';
        final remote = FakeRemote();
        var reads = 0;
        final account = session((r) async {
          if (r.url.path == '/api/auth/login') return reply(tokens);
          expect(r.url.path, '/api/client/devices');
          reads++;
          return reply({
            'items': [
              {
                ...mac,
                'os': 'windows',
                'windowsDesktopState': reads == 1 ? 'ready' : 'inactive',
              },
            ],
            'total': 1,
          });
        });
        await open(tester, account, create: () => remote);
        await tester.tap(find.text('连接'));
        await tester.pumpAndSettle();
        remote.closing = Completer<void>();
        remote.value = RemoteInfo(
          phase: paused ? RemotePhase.paused : RemotePhase.ended,
          reason: reason,
        );
        await tester.pumpAndSettle();
        if (paused) expect(remote.closeCount, 0);
        await tester.tap(find.text(paused ? '断开并使用 RDP 登录' : '使用独立 RDP 登录'));
        await tester.pump();
        expect(find.text('RDP 地址'), findsNothing);
        expect(reads, 1);
        remote.closing!.complete();
        await tester.pumpAndSettle();
        expect(remote.closed, isTrue);
        expect(remote.closeCount, 1);
        expect(reads, 2);
        expect(find.text('RDP 地址'), findsOneWidget);
        expect(find.text('账号登录 (NLA)'), findsOneWidget);
        await tester.pumpWidget(const SizedBox());
      },
    );
  }

  testWidgets('Windows recovery rejects a downgrade before showing login', (
    tester,
  ) async {
    var control = true;
    final remote = FakeRemote();
    final account = session((r) async {
      if (r.url.path == '/api/auth/login') return reply(tokens);
      expect(r.url.path, '/api/client/devices');
      return reply({
        'items': [
          {...mac, 'os': 'windows', 'permission': control ? 'control' : 'view'},
        ],
        'total': 1,
      });
    });
    await open(tester, account, create: () => remote);
    await tester.tap(find.text('连接'));
    await tester.pumpAndSettle();
    remote.value = const RemoteInfo(
      phase: RemotePhase.ended,
      reason: 'NO_ACTIVE_SESSION',
    );
    await tester.pumpAndSettle();
    control = false;
    await tester.tap(find.text('使用独立 RDP 登录'));
    await tester.pumpAndSettle();
    expect(find.text('RDP 地址'), findsNothing);
    expect(find.textContaining('需要完全控制权限'), findsOneWidget);
    await tester.tap(find.text('连接'));
    await tester.pumpAndSettle();
    expect(find.text('使用独立 RDP 登录'), findsNothing);
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets('RDP ends, reselect a fresh console with current permission', (
    tester,
  ) async {
    final requests = <Map>[];
    final remotes = <_SelectingRemote>[];
    var switched = false;
    final account = session((r) async {
      if (r.url.path == '/api/auth/login') return reply(tokens);
      if (r.url.path == '/api/client/sessions') {
        requests.add(payload(r));
        return reply(ticket);
      }
      return reply({
        'items': [
          {
            ...mac,
            'os': 'windows',
            'permission': switched ? 'view' : 'control',
            'windowsDesktops': [
              {
                'id': (switched ? 'a' : 'b') * 32,
                'sessionNumber': switched ? 1 : 4,
                'transport': switched ? 'console' : 'rdp',
                'locked': false,
              },
            ],
          },
        ],
        'total': 1,
      });
    });
    await open(
      tester,
      account,
      create: () {
        remotes.add(_SelectingRemote());
        return remotes.last;
      },
    );
    await tester.tap(find.text('连接'));
    await tester.pumpAndSettle();
    switched = true;
    remotes.single.value = const RemoteInfo(
      phase: RemotePhase.ended,
      reason: 'LOCAL_SESSION_CHANGED',
    );
    await tester.pumpAndSettle();
    expect(find.text('重新选择桌面'), findsOneWidget);
    await tester.tap(find.text('重新选择桌面'));
    await tester.pumpAndSettle();
    expect(remotes.single.closed, isTrue);
    expect(requests, hasLength(2));
    await tester.tap(find.text('本地控制台 · 会话 1'));
    await tester.pumpAndSettle();
    expect(remotes, hasLength(2));
    expect(requests[2]['desktopId'], 'a' * 32);
    expect(requests[2]['permission'], 'view');
    expect(requests[2].containsKey('reconnectOf'), isFalse);
    expect(find.text('仅查看'), findsOneWidget);
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets('the logon screen can be chosen like any other desktop', (
    tester,
  ) async {
    final requests = <Map>[];
    final account = session((r) async {
      if (r.url.path == '/api/auth/login') return reply(tokens);
      if (r.url.path == '/api/client/sessions') {
        requests.add(payload(r));
        return reply(ticket);
      }
      return reply({
        'items': [
          {
            ...mac,
            'os': 'windows',
            'windowsDesktops': [
              {
                'id': 'c' * 32,
                'sessionNumber': 1,
                'transport': 'console',
                'locked': false,
                'logonScreen': true,
              },
              {
                'id': 'b' * 32,
                'sessionNumber': 4,
                'transport': 'rdp',
                'locked': false,
              },
            ],
          },
        ],
        'total': 1,
      });
    });
    await open(tester, account, create: _SelectingRemote.new);
    await tester.tap(find.text('连接'));
    await tester.pumpAndSettle();
    expect(find.text('选择 Windows 桌面'), findsOneWidget);
    final row = find.widgetWithText(ListTile, 'Windows 登录界面 · 会话 1');
    expect(
      find.descendant(of: row, matching: find.byIcon(Icons.login)),
      findsOneWidget,
    );
    await tester.tap(row);
    await tester.pumpAndSettle();
    expect(requests.first['desktopId'], 'c' * 32);
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets(
    'inactive Windows waits for a usable desktop before issuing a new ticket',
    (tester) async {
      final requests = <Map>[];
      var state = 'inactive';
      final account = session((r) async {
        if (r.url.path == '/api/auth/login') return reply(tokens);
        if (r.url.path == '/api/client/sessions') {
          requests.add(payload(r));
          return reply(ticket);
        }
        return reply({
          'items': [
            {...mac, 'os': 'windows', 'windowsDesktopState': state},
          ],
          'total': 1,
        });
      });
      await open(tester, account, create: _SelectingRemote.new);
      await tester.tap(find.text('连接'));
      await tester.pumpAndSettle();
      expect(requests, isEmpty);
      expect(find.text('等待 Windows 桌面'), findsOneWidget);
      state = 'locked';
      await tester.pump(const Duration(seconds: 4));
      await tester.pumpAndSettle();
      expect(find.textContaining('Windows 已锁定'), findsOneWidget);
      expect(find.text('连接此桌面'), findsNothing);
      expect(requests, isEmpty);
      state = 'unavailable';
      await tester.pump(const Duration(seconds: 4));
      await tester.pumpAndSettle();
      expect(find.textContaining('Windows 已锁定'), findsNothing);
      expect(find.text('连接此桌面'), findsNothing);
      expect(requests, isEmpty);
      state = 'ready';
      await tester.pump(const Duration(seconds: 4));
      await tester.pumpAndSettle();
      expect(requests, isEmpty);
      await tester.tap(find.text('连接此桌面'));
      await tester.pumpAndSettle();
      expect(requests.first['deviceId'], mac['id']);
      expect(requests.first.containsKey('reconnectOf'), isFalse);
      await tester.pumpWidget(const SizedBox());
    },
  );

  testWidgets(
    'reconnecting a single Windows companion creates a new native view',
    (tester) async {
      final remotes = <_SelectingRemote>[];
      final requests = <Map>[];
      final account = session((r) async {
        if (r.url.path == '/api/auth/login') return reply(tokens);
        if (r.url.path == '/api/client/sessions') {
          requests.add(payload(r));
          return reply(ticket);
        }
        return reply({
          'items': [
            {...mac, 'os': 'windows', 'windowsDesktopState': 'ready'},
          ],
          'total': 1,
        });
      });
      await open(
        tester,
        account,
        create: () {
          remotes.add(_SelectingRemote());
          return remotes.last;
        },
      );
      await tester.tap(find.text('连接'));
      await tester.pumpAndSettle();
      remotes.single.value = const RemoteInfo(
        phase: RemotePhase.ended,
        reason: 'LOCAL_SESSION_CHANGED',
      );
      await tester.pumpAndSettle();
      await tester.tap(find.text('刷新并重新连接'));
      await tester.pumpAndSettle();
      expect(remotes, hasLength(2));
      expect(requests, hasLength(4));
      expect(find.byType(Texture), findsOneWidget);
      await tester.pumpWidget(const SizedBox());
    },
  );

  testWidgets(
    'older server offers Windows sign-in on a failed connection and stops after revocation',
    (tester) async {
      var granted = true;
      final remote = FakeRemote();
      final account = session((r) async {
        if (r.url.path == '/api/auth/login') return reply(tokens);
        if (r.url.path != '/api/client/devices') fail('unexpected connection');
        return reply({
          'items': [
            if (granted) {...mac, 'os': 'windows'},
          ],
          'total': granted ? 1 : 0,
        });
      });
      await open(tester, account, create: () => remote);
      await tester.tap(find.text('连接'));
      await tester.pumpAndSettle();
      remote.value = const RemoteInfo(
        phase: RemotePhase.ended,
        reason: 'NO_ACTIVE_SESSION',
      );
      await tester.pumpAndSettle();
      await tester.tap(find.text('刷新并重新连接'));
      await tester.pumpAndSettle();
      expect(find.text('登录后重试'), findsOneWidget);
      granted = false;
      await tester.pump(const Duration(seconds: 4));
      await tester.pumpAndSettle();
      expect(find.text('登录后重试'), findsNothing);
      expect(find.textContaining('权限已变更'), findsOneWidget);
      await tester.pumpWidget(const SizedBox());
    },
  );

  testWidgets(
    'Windows picker refreshes a stale inactive status as soon as it opens',
    (tester) async {
      var state = 'inactive';
      final account = session((r) async {
        if (r.url.path == '/api/auth/login') return reply(tokens);
        if (r.url.path != '/api/client/devices') fail('unexpected session');
        return reply({
          'items': [
            {...mac, 'os': 'windows', 'windowsDesktopState': state},
          ],
          'total': 1,
        });
      });
      await open(tester, account);
      state = 'locked';
      await tester.tap(find.text('连接'));
      await tester.pumpAndSettle();
      expect(find.textContaining('Windows 已锁定'), findsOneWidget);
      expect(find.text('连接此桌面'), findsNothing);
      await tester.pumpWidget(const SizedBox());
    },
  );

  testWidgets(
    'a locked console cannot be selected or used to launch sign-in with view permission',
    (tester) async {
      final account = session((r) async {
        if (r.url.path == '/api/auth/login') return reply(tokens);
        if (r.url.path != '/api/client/devices') {
          fail('unexpected session request');
        }
        return reply({
          'items': [
            {
              ...mac,
              'os': 'windows',
              'permission': 'view',
              'windowsDesktops': [
                {
                  'id': 'c' * 32,
                  'sessionNumber': 3,
                  'transport': 'console',
                  'locked': true,
                },
              ],
            },
          ],
          'total': 1,
        });
      });
      await open(tester, account);
      await tester.tap(find.text('连接'));
      await tester.pumpAndSettle();
      expect(find.text('等待 Windows 桌面'), findsOneWidget);
      expect(find.textContaining('Windows 已锁定'), findsOneWidget);
      expect(find.textContaining('暂无活动桌面'), findsNothing);
      expect(find.text('使用独立 RDP 登录'), findsNothing);
      expect(find.byTooltip('独立 RDP 登录'), findsNothing);
      await tester.tap(find.text('本地控制台 · 会话 3'));
      await tester.pumpAndSettle();
      expect(find.text('已锁屏'), findsOneWidget);
      await tester.tap(find.text('取消'));
      await tester.pumpAndSettle();
      await tester.pumpWidget(const SizedBox());
    },
  );

  testWidgets('startup retry stops and shows an expired login', (tester) async {
    await session((_) async => reply(tokens)).login(origin, 'sam', 'pw');
    var attempts = 0;
    final account = session(
      (_) async => reply(null, status: ++attempts == 1 ? 503 : 401),
    );
    await tester.pumpWidget(
      DeskApp(account: account, createRemote: FakeRemote.new),
    );
    await tester.pumpAndSettle();
    expect(find.textContaining('自动重试登录'), findsOneWidget);
    await tester.pump(const Duration(seconds: 16));
    await tester.pumpAndSettle();
    expect(find.text('登录已失效，请重新登录'), findsOneWidget);
    await tester.pump(const Duration(seconds: 16));
    expect(attempts, 2);
    await tester.pumpWidget(const SizedBox());
    account.dispose();
  });

  testWidgets('choose a Windows desktop and retain that target on reconnect', (
    tester,
  ) async {
    final requests = <Map>[];
    final account = session((r) async {
      if (r.url.path == '/api/auth/login') return reply(tokens);
      if (r.url.path == '/api/client/sessions') {
        requests.add(payload(r));
        return reply(ticket);
      }
      return reply({
        'items': [
          {
            ...mac,
            'os': 'windows',
            'windowsDesktops': [
              {
                'id': 'a' * 32,
                'sessionNumber': 1,
                'transport': 'console',
                'locked': true,
              },
              {
                'id': 'b' * 32,
                'sessionNumber': 4,
                'transport': 'rdp',
                'locked': false,
              },
            ],
          },
        ],
        'total': 1,
      });
    });
    await open(tester, account, create: _SelectingRemote.new);
    await tester.tap(find.text('连接'));
    await tester.pumpAndSettle();
    expect(find.text('选择 Windows 桌面'), findsOneWidget);
    await tester.tap(find.text('本地控制台 · 会话 1'));
    await tester.pumpAndSettle();
    expect(requests, isEmpty);
    await tester.tap(find.text('RDP · 会话 4'));
    await tester.pumpAndSettle();
    expect(requests.map((r) => r['desktopId']), ['b' * 32, 'b' * 32]);
    expect(requests.last['reconnectOf'], 'original');
    expect(find.text('RDP · 会话 4'), findsOneWidget);
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets(
    'first login shows local QR, accepts activation and lists authorized devices',
    (tester) async {
      final account = session(
        (r) async => switch (r.url.path) {
          '/api/auth/login' => reply({
            'step': 'setup',
            'challengeToken': 'old',
          }),
          '/api/auth/totp/setup' => reply({
            'uri': 'otpauth://totp/Desk:sam?secret=ABCDE',
            'secret': 'ABCDE',
            'challengeToken': 'new',
          }),
          '/api/auth/totp/activate' => reply(tokens),
          '/api/client/devices' => reply({
            'items': [mac, linux],
            'total': 2,
          }),
          _ => fail(r.url.path),
        },
      );
      await open(tester, account);
      expect(find.byType(QrImageView), findsOneWidget);
      expect(find.textContaining('ABCDE'), findsOneWidget);
      await tester.enterText(find.byType(TextField).last, '123456');
      await tester.tap(find.text('绑定并登录'));
      await tester.pumpAndSettle();
      expect(find.text('Studio'), findsOneWidget);
      expect(find.text('macOS'), findsOneWidget);
      expect(find.text('Server'), findsOneWidget);
      expect(find.text('Linux'), findsOneWidget);
      expect(find.text('仅查看'), findsOneWidget);
      expect(find.text('完全控制'), findsOneWidget);
      await tester.enterText(find.byType(TextField).first, 'LINUX');
      await tester.pumpAndSettle();
      expect(find.text('Studio'), findsNothing);
      expect(find.text('Server'), findsOneWidget);
      expect(find.text('连接').hitTestable(), findsNothing);
      await tester.pumpWidget(const SizedBox());
    },
  );
  testWidgets('login challenge failure returns to empty password field', (
    tester,
  ) async {
    final account = session(
      (r) async => r.url.path == '/api/auth/login'
          ? reply({'step': 'totp', 'challengeToken': 'old'})
          : reply(null, status: 401),
    );
    await open(tester, account);
    expect(find.byType(QrImageView), findsNothing);
    await tester.enterText(find.byType(TextField).last, '123456');
    await tester.tap(find.text('验证并登录'));
    await tester.pumpAndSettle();
    expect(find.textContaining('验证码错误'), findsOneWidget);
    expect(
      tester.widget<TextField>(find.byType(TextField).last).controller!.text,
      isEmpty,
    );
  });
  testWidgets('10 second refresh removes revoked devices, settings logs out', (
    tester,
  ) async {
    var pages = 0;
    final account = session(
      (r) async => switch (r.url.path) {
        '/api/auth/login' => reply(tokens),
        '/api/client/devices' =>
          ++pages == 1
              ? reply({
                  'items': [mac],
                  'total': 1,
                })
              : reply({'items': [], 'total': 0}),
        '/api/auth/logout' => reply(null),
        _ => fail(r.url.path),
      },
    );
    await open(tester, account);
    expect(find.text('Studio'), findsOneWidget);
    await tester.pump(const Duration(seconds: 10));
    await tester.pumpAndSettle();
    expect(find.text('Studio'), findsNothing);
    await tester.tap(find.text('设置'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('退出登录'));
    await tester.pumpAndSettle();
    expect(find.text('登录'), findsOneWidget);
    expect(account.signedIn, isFalse);
  });
  testWidgets('compact desktop can connect and disconnect to return to list', (
    tester,
  ) async {
    tester.view.physicalSize = const Size(590, 520);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    final account = session(
      (r) async => r.url.path == '/api/auth/login'
          ? reply(tokens)
          : reply({
              'items': [mac],
              'total': 1,
            }),
    );
    await open(tester, account);
    await tester.tap(find.text('连接'));
    await tester.pumpAndSettle();
    expect(find.byType(Texture), findsOneWidget);
    await tester.tap(find.text('断开'));
    await tester.pumpAndSettle();
    expect(find.text('Studio'), findsOneWidget);
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets(
    'return from a revoked session invalidates pre-session refreshes',
    (tester) async {
      final refresh = Completer<void>();
      final after = Completer<void>();
      var page = 0;
      final account = session((request) async {
        if (request.url.path == '/api/auth/login') return reply(tokens);
        final current = ++page;
        if (current == 2) await refresh.future;
        if (current == 3) await after.future;
        return current < 3
            ? reply({
                'items': [mac],
                'total': 1,
              })
            : reply({
                'items': [linux],
                'total': 1,
              });
      });
      final remote = FakeRemote();
      await open(tester, account, create: () => remote);
      await tester.pump(const Duration(seconds: 10));
      await tester.tap(find.text('连接'));
      await tester.pumpAndSettle();
      remote.value = const RemoteInfo(
        phase: RemotePhase.ended,
        reason: 'REVOKED',
      );
      await tester.pump();
      await tester.tap(find.text('返回设备列表'));
      await tester.pump();
      await tester.pump();
      expect(find.text('我的设备'), findsOneWidget);
      expect(find.text('Studio'), findsNothing);
      after.complete();
      await tester.pumpAndSettle();
      expect(find.text('Server'), findsOneWidget);
      refresh.complete();
      await tester.pumpAndSettle();
      expect(find.text('Studio'), findsNothing);
      expect(find.text('Server'), findsOneWidget);
      await tester.pumpWidget(const SizedBox());
    },
  );
}

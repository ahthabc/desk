import 'dart:async';
import 'dart:convert';

import 'package:desk_app/desk_app.dart';
import 'package:desk_app/desk_session.dart';
import 'package:desk_app/diagnostics.dart';
import 'package:desk_app/login.dart' show serviceSection;
import 'package:desk_app/remote.dart';
import 'package:desk_app/server_trust.dart';
import 'package:flutter/services.dart' show LogicalKeyboardKey, SystemChannels;
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:qr_flutter/qr_flutter.dart';

import 'fixtures.dart';
import 'remote_test.dart' show FakeRemote, active;

class _SelectingRemote extends FakeRemote {
  @override
  Future<void> start(String origin, IssueTicket issue) async {
    await issue('controller', '');
    await issue('controller', 'original');
  }
}

class _HandoffRemote extends FakeRemote {
  _HandoffRemote(this.publicKey) {
    value = const RemoteInfo();
  }

  final String publicKey;
  bool authorized = false;

  @override
  Future<void> start(String origin, IssueTicket issue) async {
    final grant = await issue(publicKey, '');
    authorized = grant.containsKey('ticket') && grant['error'] == null;
    if (closed) return;
    value = authorized
        ? active
        : RemoteInfo(phase: RemotePhase.ended, reason: grant['error'] ?? '');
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

  testWidgets('a device that offers its log shows it on request, to copy', (
    tester,
  ) async {
    var reads = 0;
    final account = session((r) async {
      if (r.url.path == '/api/auth/login') return reply(tokens);
      if (r.url.path == '/api/client/devices') {
        return reply({
          'items': [
            {...mac, 'serviceLog': true},
            {...linux, 'online': true},
          ],
          'total': 2,
        });
      }
      expect(r.url.path, '/api/client/devices/${mac['id']}/log');
      reads++;
      if (reads == 1) return reply(null, status: 504);
      return reply({
        'lines': ['first line', 'second line $reads'],
      });
    });
    await open(tester, account);
    // Only the device the server offers it for.
    expect(find.byTooltip('调阅日志'), findsOneWidget);
    await tester.tap(find.byTooltip('调阅日志'));
    await tester.pumpAndSettle();
    expect(find.text('服务日志 · Studio'), findsOneWidget);
    expect(find.text('设备未在限定时间内应答'), findsOneWidget);
    await tester.tap(find.text('重新调阅'));
    await tester.pumpAndSettle();
    expect(find.textContaining('first line\nsecond line 2'), findsOneWidget);
    String? copied;
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      SystemChannels.platform,
      (call) async {
        if (call.method == 'Clipboard.setData') {
          copied = (call.arguments as Map)['text'] as String;
        }
        return null;
      },
    );
    await tester.tap(find.text('复制'));
    await tester.pumpAndSettle();
    expect(copied, 'first line\nsecond line 2');
    await tester.tap(find.text('关闭'));
    await tester.pumpAndSettle();
    expect(find.text('服务日志 · Studio'), findsNothing);
    expect(reads, 2);
    await tester.pumpWidget(const SizedBox());
  });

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

  group('Windows console handoff', () {
    const ended = RemoteInfo(
      phase: RemotePhase.ended,
      reason: 'LOCAL_SESSION_CHANGED',
    );
    Future<({List<_HandoffRemote> remotes, List<Map> requests})> switchConsole(
      WidgetTester tester, {
      Map<String, Object?> device = const {},
      Map<String, Object?> desktop = const {},
      bool replaceKey = false,
      bool interacted = true,
      bool paused = true,
      bool resumed = false,
      bool reuseSession = false,
      int staleReads = 0,
      bool changeCandidate = false,
      Completer<void>? refresh,
    }) async {
      final remotes = <_HandoffRemote>[];
      final requests = <Map>[];
      var switched = false;
      var refreshes = 0;
      final account = session((r) async {
        if (r.url.path == '/api/auth/login') return reply(tokens);
        if (r.url.path == '/api/client/sessions') {
          requests.add(payload(r));
          return reply({
            ...ticket,
            'sessionId': (switched && !reuseSession ? '2' : '1') * 32,
            'devicePublicKey': (switched && replaceKey ? 'f' : 'e') * 64,
          });
        }
        expectSync(r.url.path, '/api/client/devices');
        if (switched && refresh != null) await refresh.future;
        final updated = switched && ++refreshes > staleReads;
        final firstCandidate =
            changeCandidate && updated && refreshes == staleReads + 1;
        final id = !updated
            ? 'a'
            : firstCandidate
            ? 'f'
            : 'b';
        return reply({
          'items': [
            {
              ...mac,
              'os': 'windows',
              'windowsSecureDesktop': 'granted',
              'windowsDesktopState': 'selectable',
              'windowsLogonScreen': !updated,
              'windowsDesktops': [
                {
                  'id': id * 32,
                  'sessionNumber': updated ? 2 : 5,
                  'transport': 'console',
                  'logonScreen': !updated,
                  'locked': firstCandidate,
                  'canRequestSas': true,
                  if (switched) ...desktop,
                },
              ],
              if (switched) ...device,
            },
          ],
          'total': 1,
        });
      });
      await open(
        tester,
        account,
        create: () {
          remotes.add(_HandoffRemote((remotes.isEmpty ? 'c' : 'd') * 64));
          return remotes.last;
        },
      );
      await tester.tap(find.text('连接'));
      await tester.pumpAndSettle();
      expect(requests.single['desktopId'], 'a' * 32);
      final original = remotes.single;
      if (interacted) {
        await tester.tap(find.byType(Texture));
        await tester.pump();
        await tester.sendKeyEvent(LogicalKeyboardKey.enter);
        expect(original.events, contains(('key', 40, true)));
      }
      if (paused) {
        original.value = const RemoteInfo(
          phase: RemotePhase.paused,
          reason: 'DESKTOP_UNAVAILABLE',
        );
        await tester.pump();
      }
      if (resumed) {
        original.value = active;
        await tester.pump();
        original.value = const RemoteInfo(
          phase: RemotePhase.paused,
          reason: 'DESKTOP_UNAVAILABLE',
        );
        await tester.pump();
      }
      switched = true;
      original.value = ended;
      await tester.pump();
      return (remotes: remotes, requests: requests);
    }

    Future<void> waitForRecovery(WidgetTester tester) async {
      for (var i = 0; i < 14; i++) {
        await tester.pump(const Duration(seconds: 1));
      }
    }

    testWidgets('requests one fresh grant for the new console', (tester) async {
      final (:remotes, :requests) = await switchConsole(tester);
      await waitForRecovery(tester);
      expect(remotes, hasLength(2));
      expect(remotes.first.closed, isTrue);
      expect(remotes.first.closeCount, 1);
      expect(remotes.last.authorized, isTrue);
      expect(requests, hasLength(2));
      expect(requests.last['deviceId'], requests.first['deviceId']);
      expect(requests.last['desktopId'], 'b' * 32);
      expect(requests.last['controllerPubkey'], remotes.last.publicKey);
      expect(requests.last['permission'], 'control');
      expect(requests.last.containsKey('reconnectOf'), isFalse);
      expect(find.text('本地控制台 · 会话 2'), findsOneWidget);
      expect(find.byType(Texture), findsOneWidget);
      remotes.last.value = ended;
      await waitForRecovery(tester);
      expect(requests, hasLength(2));
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets('records how a sign-in was followed', (tester) async {
      final lines = <String>[];
      Diagnostics.sink = lines.add;
      addTearDown(() => Diagnostics.sink = null);
      await switchConsole(tester, staleReads: 2);
      await waitForRecovery(tester);
      expect(lines, [
        'handoff stage=armed',
        'handoff stage=lookup',
        'handoff stage=target polls=3',
      ]);
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets('records why a sign-in was not followed', (tester) async {
      final lines = <String>[];
      Diagnostics.sink = lines.add;
      addTearDown(() => Diagnostics.sink = null);
      await switchConsole(tester, interacted: false);
      await waitForRecovery(tester);
      expect(lines, [
        'handoff stage=armed',
        'handoff stage=skipped reason=no_input',
      ]);
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets('records why no new desktop was accepted', (tester) async {
      final lines = <String>[];
      Diagnostics.sink = lines.add;
      addTearDown(() => Diagnostics.sink = null);
      await switchConsole(tester, device: {'windowsSecureDesktop': 'policy'});
      await waitForRecovery(tester);
      expect(lines, [
        'handoff stage=armed',
        'handoff stage=lookup',
        'handoff stage=lookup_failed reason=not_eligible',
      ]);
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets('can recover when pause and end share a poll', (tester) async {
      final (:remotes, :requests) = await switchConsole(tester, paused: false);
      await waitForRecovery(tester);
      expect(requests, hasLength(2));
      expect(remotes.last.authorized, isTrue);
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets('does not follow a sign-in without remote interaction', (
      tester,
    ) async {
      final (:remotes, :requests) = await switchConsole(
        tester,
        interacted: false,
      );
      await waitForRecovery(tester);
      expect(requests, hasLength(1));
      expect(remotes, hasLength(1));
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets('waits for a stale sign-in listing to be replaced', (
      tester,
    ) async {
      final (:remotes, :requests) = await switchConsole(tester, staleReads: 2);
      expect(requests, hasLength(1));
      expect(find.text('正在切换 Windows 桌面'), findsOneWidget);
      await waitForRecovery(tester);
      expect(remotes.last.authorized, isTrue);
      expect(requests, hasLength(2));
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets('a later user switch cannot follow an in-place resume', (
      tester,
    ) async {
      final (:remotes, :requests) = await switchConsole(tester, resumed: true);
      await waitForRecovery(tester);
      expect(remotes, hasLength(1));
      expect(requests, hasLength(1));
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets('a second replacement during unlock cancels recovery', (
      tester,
    ) async {
      final (:remotes, :requests) = await switchConsole(
        tester,
        changeCandidate: true,
      );
      await waitForRecovery(tester);
      expect(remotes, hasLength(1));
      expect(requests, hasLength(1));
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets('does not accept the previous session ID', (tester) async {
      final (:remotes, :requests) = await switchConsole(
        tester,
        reuseSession: true,
      );
      await waitForRecovery(tester);
      expect(requests, hasLength(2));
      expect(remotes.last.authorized, isFalse);
      await tester.pumpWidget(const SizedBox());
    });

    for (final (name, device, desktop) in [
      ('downgrade', {'permission': 'view'}, <String, Object?>{}),
      (
        'policy withdrawal',
        {'windowsSecureDesktop': 'policy'},
        <String, Object?>{},
      ),
      ('RDP', <String, Object?>{}, {'transport': 'rdp'}),
      ('locked desktop', <String, Object?>{}, {'locked': true}),
      ('same number', <String, Object?>{}, {'sessionNumber': 5}),
      (
        'multiple desktops',
        {
          'windowsDesktops': [
            for (final number in [2, 3])
              {
                'id': '$number' * 32,
                'sessionNumber': number,
                'transport': 'console',
                'locked': false,
                'canRequestSas': true,
              },
          ],
        },
        <String, Object?>{},
      ),
    ]) {
      testWidgets('refuses a new ticket after $name', (tester) async {
        final (:remotes, :requests) = await switchConsole(
          tester,
          device: device,
          desktop: desktop,
        );
        await waitForRecovery(tester);
        expect(remotes.single.closed, isTrue);
        expect(requests, hasLength(1));
        expect(find.byType(Texture), findsNothing);
        await tester.pumpWidget(const SizedBox());
      });
    }

    testWidgets('never supplies a changed device key to the new transport', (
      tester,
    ) async {
      final (:remotes, :requests) = await switchConsole(
        tester,
        replaceKey: true,
      );
      await waitForRecovery(tester);
      expect(requests, hasLength(2));
      expect(remotes.where((r) => r.authorized), [remotes.first]);
      expect(find.byType(Texture), findsNothing);
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets('disconnect cancels an outstanding desktop refresh', (
      tester,
    ) async {
      final refresh = Completer<void>();
      final (:remotes, :requests) = await switchConsole(
        tester,
        refresh: refresh,
      );
      await tester.pump(const Duration(seconds: 1));
      await tester.tap(find.text('断开'));
      await tester.pump();
      refresh.complete();
      await waitForRecovery(tester);
      expect(remotes.single.closed, isTrue);
      expect(requests, hasLength(1));
      expect(find.text('连接'), findsOneWidget);
      await tester.pumpWidget(const SizedBox());
    });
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

  Map<String, Object?> unlockableConsole() => {
    'id': 'a' * 32,
    'sessionNumber': 1,
    'transport': 'console',
    'locked': true,
    // The server sets it only when the tickets it signs carry the permission.
    'canRequestSas': true,
  };

  testWidgets('a locked console the device can unlock is a desktop to choose', (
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
              unlockableConsole(),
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
    // The lock is no reason to wait: the device serves it through its secure worker.
    expect(find.text('选择 Windows 桌面'), findsOneWidget);
    expect(find.textContaining('Windows 已锁定'), findsNothing);
    final row = find.widgetWithText(ListTile, '本地控制台 · 会话 1');
    expect(
      find.descendant(of: row, matching: find.byIcon(Icons.lock_outline)),
      findsOneWidget,
    );
    expect(find.text('已锁屏 · 可远程解锁'), findsOneWidget);
    await tester.tap(row);
    await tester.pumpAndSettle();
    expect(requests.first['desktopId'], 'a' * 32);
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets(
    'a sole locked console with the permission connects from the list',
    (tester) async {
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
              'windowsDesktops': [unlockableConsole()],
            },
          ],
          'total': 1,
        });
      });
      await open(tester, account, create: _SelectingRemote.new);
      // The list names the lock, and that the remote can open it, instead of
      // promising a desktop that is not there.
      expect(find.text('Windows · 已锁屏 · 可远程解锁'), findsOneWidget);
      await tester.tap(find.text('连接'));
      await tester.pumpAndSettle();
      expect(find.text('等待 Windows 桌面'), findsNothing);
      expect(requests.first['desktopId'], 'a' * 32);
      await tester.pumpWidget(const SizedBox());
    },
  );

  testWidgets('a locked console says which key is missing', (tester) async {
    final account = session((r) async {
      if (r.url.path == '/api/auth/login') return reply(tokens);
      if (r.url.path != '/api/client/devices') fail('unexpected session');
      return reply({
        'items': [
          {
            ...mac,
            'os': 'windows',
            // The administrator has not enabled the device for secure desktops.
            'windowsSecureDesktop': 'policy',
            'windowsDesktops': [
              {
                'id': 'e' * 32,
                'sessionNumber': 1,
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
    expect(find.text('Windows · 已锁屏 · 管理员未开启安全桌面访问'), findsOneWidget);
    await tester.tap(find.text('连接'));
    await tester.pumpAndSettle();
    expect(find.text('等待 Windows 桌面'), findsOneWidget);
    expect(
      find.text('Windows 已锁定，管理员未开启安全桌面访问，无法远程解锁。请在被控电脑上解锁。'),
      findsOneWidget,
    );
    expect(find.text('已锁屏 · 管理员未开启安全桌面访问'), findsOneWidget);
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets(
    'an older device program is named when it reports no desktop at all',
    (tester) async {
      // It cannot report the sign-in screen, so the server sees no desktop.
      // All the server can add is that the program cannot do secure desktops.
      final account = session((r) async {
        if (r.url.path == '/api/auth/login') return reply(tokens);
        if (r.url.path != '/api/client/devices') fail('unexpected session');
        return reply({
          'items': [
            {
              ...mac,
              'os': 'windows',
              'windowsDesktopState': 'inactive',
              'windowsSecureDesktop': 'device',
            },
          ],
          'total': 1,
        });
      });
      await open(tester, account);
      await tester.tap(find.text('连接'));
      await tester.pumpAndSettle();
      expect(find.text('等待 Windows 桌面'), findsOneWidget);
      expect(
        find.text(
          '设备在线，Desk 未检测到活动桌面。请在被控电脑上登录或解锁 Windows。若 RDP 已断开，请重新连接并保持会话。'
          '被控端的 Desk 版本不支持安全桌面访问，停在登录界面时这里只会显示无活动桌面。升级被控端后才能在登录界面和锁屏上远控。',
        ),
        findsOneWidget,
      );
      await tester.tap(find.text('取消'));
      await tester.pumpAndSettle();
      await tester.pumpWidget(const SizedBox());
    },
  );

  testWidgets("a client's own device says what it needs, not that it is old", (
    tester,
  ) async {
    // Enrolled through the approval flow, it reads like a service in the list.
    // Only the server knows that the program online is Desk's own local device,
    // which never serves a sign-in screen, however new it is.
    final account = session((r) async {
      if (r.url.path == '/api/auth/login') return reply(tokens);
      if (r.url.path != '/api/client/devices') fail('unexpected session');
      return reply({
        'items': [
          {
            ...mac,
            'os': 'windows',
            'windowsDesktopState': 'inactive',
            'windowsSecureDesktop': 'device',
            'desktopClient': true,
          },
        ],
        'total': 1,
      });
    });
    await open(tester, account);
    await tester.tap(find.text('连接'));
    await tester.pumpAndSettle();
    expect(find.text('等待 Windows 桌面'), findsOneWidget);
    expect(
      find.text(
        '这是 Desk 客户端的本机设备，不是系统服务：只有那台电脑上有人登录、Desk 保持运行并开启「允许远程控制」，且远程桌面保持连接时才能连接。'
        '要在没人登录或锁屏时连接，请用安装包为那台电脑的系统服务入网。',
      ),
      findsOneWidget,
    );
    expect(find.textContaining('版本不支持'), findsNothing);
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets(
    'a sign-in screen without the permission is not a device without a desktop',
    (tester) async {
      // The device reports its logon screen even to an account without the permission.
      var logonScreen = false;
      final account = session((r) async {
        if (r.url.path == '/api/auth/login') return reply(tokens);
        if (r.url.path != '/api/client/devices') fail('unexpected session');
        return reply({
          'items': [
            {
              ...mac,
              'os': 'windows',
              'permission': 'view',
              'windowsDesktopState': 'inactive',
              'windowsSecureDesktop': 'view',
              'windowsLogonScreen': logonScreen,
            },
          ],
          'total': 1,
        });
      });
      await open(tester, account);
      expect(find.text('Windows · 无活动会话'), findsOneWidget);
      logonScreen = true;
      await tester.tap(find.text('连接'));
      await tester.pumpAndSettle();
      expect(find.text('等待 Windows 桌面'), findsOneWidget);
      expect(
        find.text('Windows 停在登录界面，没有用户登录。需要完全控制权限，无法远程登录。请在被控电脑上登录。'),
        findsOneWidget,
      );
      await tester.tap(find.text('取消'));
      await tester.pumpAndSettle();
      await tester.pumpWidget(const SizedBox());
    },
  );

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

  testWidgets('连接设置 is one step from a signed-in account too', (tester) async {
    // The system service is enrolled from there. It must not take a sign-out.
    final asked = <String?>[];
    serviceSection = (server, ca) {
      asked.add(server);
      return const Text('the device service');
    };
    addTearDown(() => serviceSection = null);
    final account = session(
      (r) async => switch (r.url.path) {
        '/api/auth/login' => reply(tokens),
        '/api/client/devices' => reply({'items': <Object?>[], 'total': 0}),
        _ => fail(r.url.path),
      },
    );
    await open(tester, account);
    await tester.tap(find.text('设置'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('连接设置'));
    await tester.pumpAndSettle();
    expect(find.text('保存并关闭'), findsOneWidget);
    expect(find.text('the device service'), findsOneWidget);
    expect(asked, isNotEmpty);
    // Closed with the same address: the account stays, nothing is switched.
    await tester.tap(find.text('保存并关闭'));
    await tester.pumpAndSettle();
    expect(find.text('连接设置'), findsOneWidget);
    expect(account.signedIn, isTrue);
    expect(
      tester
          .widget<FilledButton>(find.widgetWithText(FilledButton, '保存并切换'))
          .onPressed,
      isNull,
    );
    await tester.pumpWidget(const SizedBox());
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

  // The settings need no account. What they decide is where the form signs
  // in and which CA it trusts on the way there.
  Future<DeskSession> form(
    WidgetTester tester, {
    Map<String, String> saved = const {},
  }) async {
    FlutterSecureStorage.setMockInitialValues(saved);
    final account = session(
      (r) async => fail('nothing is sent before sign-in'),
    );
    tester.view.physicalSize = const Size(1400, 1000);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(
      DeskApp(account: account, createRemote: FakeRemote.new),
    );
    await tester.pumpAndSettle();
    addTearDown(account.dispose);
    return account;
  }

  testWidgets('连接设置 opens on the empty form, before any sign-in', (
    tester,
  ) async {
    final built = <String?>[];
    serviceSection = (server, ca) {
      built.add(server);
      return const Text('the device service');
    };
    addTearDown(() => serviceSection = null);
    await form(tester);
    expect(find.text('连接设置'), findsOneWidget);
    expect(find.text('已信任自定义 CA 证书'), findsNothing);
    expect(find.text('更改'), findsNothing);

    await tester.tap(find.text('连接设置'));
    await tester.pumpAndSettle();
    expect(find.text('保存并关闭'), findsOneWidget);
    expect(
      find.text('请先填写 HTTPS 服务器地址，例如 https://desk.example.com:8443'),
      findsOneWidget,
    );
    expect(find.text('the device service'), findsOneWidget);
    expect(built.last, isNull);

    // The address typed here becomes the form's address.
    final field = find.descendant(
      of: find.byType(AlertDialog),
      matching: find.byWidgetPredicate(
        (widget) =>
            widget is TextField &&
            widget.decoration?.hintText == 'https://desk.example.com:8443',
      ),
    );
    await tester.enterText(field, origin);
    await tester.pumpAndSettle();
    expect(built.last, origin);
    await tester.tap(find.text('保存并关闭'));
    await tester.pumpAndSettle();
    expect(find.text('保存并关闭'), findsNothing);
    expect(find.text('the device service'), findsNothing);
    expect(
      tester.widget<TextField>(find.byType(TextField).first).controller!.text,
      origin,
    );
    // An address alone trusts nobody but the system.
    expect(find.text('已信任自定义 CA 证书'), findsNothing);
  });

  testWidgets('a CA chosen for the server is named under its address, only', (
    tester,
  ) async {
    const pem =
        '-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n';
    await form(
      tester,
      saved: {
        // Signed out last time on this server.
        ServerTrust.standardProfile: jsonEncode({'origin': origin}),
        '${ServerTrust.standardProfile}.trust': jsonEncode({
          origin: {'ca': base64Encode(utf8.encode(pem)), 'name': 'ca.pem'},
        }),
      },
    );
    expect(find.text('已信任自定义 CA 证书'), findsOneWidget);

    // The CA belongs to the address; another address shows nothing.
    final field = find.byType(TextField).first;
    await tester.enterText(field, 'https://other.example:8443');
    await tester.pumpAndSettle();
    expect(find.text('已信任自定义 CA 证书'), findsNothing);
    expect(find.text('更改'), findsNothing);
    await tester.enterText(field, origin);
    await tester.pumpAndSettle();
    expect(find.text('已信任自定义 CA 证书'), findsOneWidget);

    // 更换 opens the CA's own page; clearing it there clears it here.
    await tester.tap(find.text('更改'));
    await tester.pumpAndSettle();
    expect(find.text('ca.pem'), findsOneWidget);
    await tester.tap(find.text('清除'));
    await tester.pumpAndSettle();
    expect(find.text('ca.pem'), findsNothing);
    await tester.tap(find.text('保存并关闭'));
    await tester.pumpAndSettle();
    expect(find.text('已信任自定义 CA 证书'), findsNothing);
    expect(find.text('更改'), findsNothing);
    expect(await ServerTrust.standardCa(origin), isNull);
  });
}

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

import 'package:desk_app/desk_session.dart';
import 'package:desk_app/remote.dart';
import 'package:desk_app/windows_login.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import 'fixtures.dart';
import 'remote_test.dart' show FakeRemote;

void main() {
  setUp(freshStorage);
  late FakeRemote remote;
  late bool control;
  final opened = <Map<String, dynamic>>[];
  Future<void> open(WidgetTester tester) async {
    opened.clear();
    remote = FakeRemote();
    control = true;
    final pc = {...mac, 'os': 'windows'};
    final account = session((r) async {
      if (r.url.path == '/api/auth/login') return reply(tokens);
      expect(r.url.path, '/api/client/devices');
      expect(r.body, isEmpty);
      return reply({
        'items': [
          {...pc, 'permission': control ? 'control' : 'view'},
        ],
        'total': 1,
      });
    });
    await account.login(origin, 'sam', 'password');
    await tester.pumpWidget(
      MaterialApp(
        home: WindowsLoginPage(
          account: account,
          device: Device.fromJson(pc),
          onExit: () {},
          create: (options) {
            opened.add(Map.of(options));
            return remote;
          },
        ),
      ),
    );
    await tester.pumpAndSettle();
  }

  Future<void> submit(WidgetTester tester) async {
    final button = find.text('连接 Windows');
    await tester.ensureVisible(button);
    await tester.tap(button);
    await tester.pumpAndSettle();
  }

  testWidgets(
    'NLA is local to the connection and control revocation closes it',
    (tester) async {
      await open(tester);
      final fields = find.byType(TextField);
      await tester.enterText(fields.at(0), 'pc.test:3390');
      await tester.enterText(fields.at(1), r'CORP\sam');
      expect(tester.widget<TextField>(fields.at(2)).obscureText, isTrue);
      await tester.enterText(fields.at(2), 'test-only');
      await submit(tester);
      expect(opened.single['password'], 'test-only');
      expect(opened.single['graphical'], false);
      expect(find.text('pc.test:3390'), findsOneWidget);
      expect(find.byType(Texture), findsOneWidget);
      await tester.tap(find.byTooltip('发送 Ctrl+Alt+Delete'));
      expect(remote.events, contains(('key', 0x4c, true)));
      control = false;
      await tester.pump(const Duration(seconds: 11));
      await tester.pumpAndSettle();
      expect(remote.closed, isTrue);
      expect(find.byType(Texture), findsNothing);
      expect(tester.widget<TextField>(fields.at(2)).controller!.text, isEmpty);
      await tester.pumpWidget(const SizedBox());
    },
  );
  testWidgets('graphical sign-in never forwards form credentials or retries', (
    tester,
  ) async {
    await open(tester);
    final fields = find.byType(TextField);
    await tester.enterText(fields.at(2), 'test-only');
    await tester.tap(find.text('Windows 登录画面'));
    await tester.pumpAndSettle();
    await tester.enterText(fields.first, 'rdp://pc');
    await submit(tester);
    expect(opened, isEmpty);
    await tester.enterText(fields.first, 'pc.test');
    await submit(tester);
    expect(opened.single, {'host': 'pc.test', 'graphical': true, 'pin': ''});
    remote.value = const RemoteInfo(
      phase: RemotePhase.ended,
      reason: 'RDP_NLA_REQUIRED',
    );
    await tester.pumpAndSettle();
    expect(find.textContaining('网络级身份验证'), findsOneWidget);
    await tester.tap(find.text('返回登录'));
    await tester.pumpAndSettle();
    expect(opened, hasLength(1));
    await tester.pumpWidget(const SizedBox());
  });
  testWidgets('permission checked just before connecting', (tester) async {
    await open(tester);
    final fields = find.byType(TextField);
    await tester.enterText(fields.first, 'pc.test');
    await tester.enterText(fields.at(1), 'sam');
    await tester.enterText(fields.at(2), 'test-only');
    control = false;
    await submit(tester);
    expect(opened, isEmpty);
    expect(tester.widget<TextField>(fields.at(2)).controller!.text, isEmpty);
    await tester.pumpWidget(const SizedBox());
  });
  testWidgets(
    'RDP disconnect returns to the same endpoint without replaying a password',
    (tester) async {
      await open(tester);
      final fields = find.byType(TextField);
      await tester.enterText(fields.first, 'pc.test');
      await tester.enterText(fields.at(1), 'sam');
      await tester.enterText(fields.at(2), 'test-only');
      await submit(tester);
      remote.value = const RemoteInfo(
        phase: RemotePhase.ended,
        reason: 'CHANNEL_LOST',
      );
      await tester.pumpAndSettle();
      expect(find.text('使用独立 RDP 登录'), findsNothing);
      await tester.tap(find.text('重新登录 Windows'));
      await tester.pumpAndSettle();
      expect(remote.closed, isTrue);
      expect(
        tester.widget<TextField>(fields.first).controller!.text,
        'pc.test',
      );
      expect(tester.widget<TextField>(fields.at(1)).controller!.text, 'sam');
      expect(tester.widget<TextField>(fields.at(2)).controller!.text, isEmpty);
      await submit(tester);
      expect(opened, hasLength(1));
      remote = FakeRemote();
      await tester.enterText(fields.at(2), 'second-test-only');
      await submit(tester);
      expect(opened, hasLength(2));
      expect(opened.last['password'], 'second-test-only');
      expect(find.byType(Texture), findsOneWidget);
      await tester.pumpWidget(const SizedBox());
    },
  );
}

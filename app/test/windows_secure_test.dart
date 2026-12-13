import 'package:desk_app/desk_session.dart';
import 'package:desk_app/remote.dart';
import 'package:desk_app/remote_view.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import 'fixtures.dart';
import 'remote_test.dart' show FakeRemote, active;

Map<String, Object?> logonScreen({
  String transport = 'console',
  Object? logon = true,
  bool sas = true,
}) => {
  'id': 'c' * 32,
  'sessionNumber': 1,
  'transport': transport,
  'locked': false,
  'canRequestSas': sas,
  'logonScreen': logon,
};

void main() {
  test('the logon screen is a console desktop with its own label', () {
    final desktop = WindowsDesktop.parse([logonScreen()]).single;
    expect(desktop.logonScreen, isTrue);
    expect(desktop.label, 'Windows 登录界面 · 会话 1');
    expect(desktop.canRequestSas, isTrue);
    final user = WindowsDesktop.parse([logonScreen(logon: null)]).single;
    expect(user.logonScreen, isFalse);
    expect(user.label, '本地控制台 · 会话 1');
  });

  test('a logon screen outside the console or with a bad flag is rejected', () {
    for (final bad in [
      logonScreen(transport: 'rdp'),
      logonScreen(transport: 'ica'),
      logonScreen(logon: 'yes'),
    ]) {
      expect(() => WindowsDesktop.parse([bad]), throwsA(isA<DeskError>()));
    }
  });

  group('remote view on a Windows secure desktop', () {
    late FakeRemote remote;
    setUp(() => remote = FakeRemote());

    Future<void> open(WidgetTester tester) async {
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = const Size(1000, 600);
      addTearDown(tester.view.reset);
      final pc = Device.fromJson({
        ...mac,
        'os': 'windows',
        'windowsDesktops': [logonScreen()],
      });
      await tester.pumpWidget(
        MaterialApp(
          home: RemoteView(
            device: pc,
            desktop: pc.desktops.single,
            origin: origin,
            remote: remote,
            issue: (_, _) async => ticket,
            onExit: () {},
          ),
        ),
      );
      await tester.pumpAndSettle();
    }

    testWidgets('labels only an active secure epoch', (tester) async {
      await open(tester);
      expect(find.text('Windows 安全桌面'), findsNothing);
      remote.value = RemoteInfo(
        phase: RemotePhase.active,
        textureId: active.textureId,
        width: active.width,
        height: active.height,
        canControl: true,
        secure: true,
      );
      await tester.pump();
      expect(find.text('Windows 登录界面 · 会话 1'), findsOneWidget);
      expect(find.text('Windows 安全桌面'), findsOneWidget);
      remote.value = const RemoteInfo(phase: RemotePhase.paused, secure: true);
      await tester.pump();
      expect(find.text('Windows 安全桌面'), findsNothing);
    });

    testWidgets('Ctrl+Alt+Delete on a secure desktop does not send the user '
        'to the remote computer', (tester) async {
      await open(tester);
      remote.value = RemoteInfo(
        phase: RemotePhase.active,
        textureId: active.textureId,
        width: active.width,
        height: active.height,
        canControl: true,
        secure: true,
      );
      await tester.pump();
      await tester.tap(find.byTooltip('发送 Ctrl+Alt+Delete'));
      await tester.pump();
      expect(remote.events, contains('sas'));
      expect(find.textContaining('需在本机操作'), findsNothing);
      expect(find.textContaining('系统策略决定是否响应'), findsOneWidget);
    });
  });
}

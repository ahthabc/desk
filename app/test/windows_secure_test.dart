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

Map<String, Object?> lockedConsole({
  bool sas = false,
  String transport = 'console',
  int number = 1,
}) => {
  'id': 'd' * 32,
  'sessionNumber': number,
  'transport': transport,
  'locked': true,
  'canRequestSas': sas,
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

  test('a locked console opens to the remote only with the permission', () {
    final granted = WindowsDesktop.parse([lockedConsole(sas: true)]).single;
    expect(granted.canRequestSas, isTrue);
    expect(granted.remoteUnlockable, isTrue);
    final denied = WindowsDesktop.parse([lockedConsole()]).single;
    expect(denied.canRequestSas, isFalse);
    expect(denied.remoteUnlockable, isFalse);
    // An unlocked console keeps the permission without being a lock to open.
    expect(
      WindowsDesktop.parse([logonScreen(logon: null)]).single.remoteUnlockable,
      isFalse,
    );
    // A locked RDP or ICA session never carries it, whatever the server says.
    for (final transport in ['rdp', 'ica']) {
      final remote = WindowsDesktop.parse([
        lockedConsole(sas: true, transport: transport),
      ]).single;
      expect(remote.canRequestSas, isFalse);
      expect(remote.remoteUnlockable, isFalse);
    }
  });

  test(
    'a device waits for Windows only while no locked console can be opened',
    () {
      Device device(List<Object?> desktops) => Device.fromJson({
        ...mac,
        'os': 'windows',
        'windowsDesktops': desktops,
      });
      final user = logonScreen(logon: null);
      final waiting = device([lockedConsole()]);
      expect(waiting.locked, isTrue);
      expect(waiting.waitingForWindows, isTrue);
      final unlockable = device([lockedConsole(sas: true)]);
      expect(unlockable.locked, isTrue);
      expect(unlockable.waitingForWindows, isFalse);
      final mixed = device([lockedConsole(number: 2), user]);
      expect(mixed.locked, isFalse);
      expect(mixed.waitingForWindows, isFalse);
    },
  );

  test('the list tells locked, signed out, inactive and no permission apart', () {
    Device device(Map<String, Object?> extra) =>
        Device.fromJson({...mac, 'os': 'windows', ...extra});

    // Locked, and the server signs the permission into this account's tickets.
    final open = device({
      'windowsDesktops': [lockedConsole(sas: true)],
      'windowsSecureDesktop': 'granted',
    });
    expect(open.windowsLabel, '已锁屏 · 可远程解锁');
    expect(open.waitingForWindows, isFalse);
    expect(open.secureDesktopBlock, isNull);
    // Locked, and the server says what stands in the way.
    for (final (scope, reason) in [
      ('view', '需要完全控制权限'),
      ('device', '被控端版本不支持安全桌面访问'),
      ('policy', '管理员未开启安全桌面访问'),
    ]) {
      final closed = device({
        'windowsDesktops': [lockedConsole()],
        'windowsSecureDesktop': scope,
      });
      expect(closed.windowsLabel, '已锁屏 · $reason');
      expect(closed.secureDesktopBlock, reason);
      expect(closed.waitingForWindows, isTrue);
    }
    // An older server reports the lock but not the reason.
    final older = device({
      'windowsDesktops': [lockedConsole()],
    });
    expect(older.windowsLabel, '已锁屏');
    expect(older.secureDesktopBlock, isNull);
    expect(
      device({
        'windowsDesktops': [lockedConsole()],
        'windowsSecureDesktop': 'nonsense',
      }).windowsLabel,
      '已锁屏',
    );

    // Nobody is signed in. With the permission the logon screen is a desktop.
    final signIn = device({
      'windowsDesktops': [logonScreen()],
      'windowsSecureDesktop': 'granted',
    });
    expect(signIn.logonScreen, isTrue);
    expect(signIn.windowsLabel, '未登录 · 可远程登录');
    expect(signIn.waitingForWindows, isFalse);
    // Without it the device only reports the screen. That is still not a
    // device without an active session.
    final signedOut = device({
      'windowsDesktopState': 'inactive',
      'windowsSecureDesktop': 'policy',
      'windowsLogonScreen': true,
    });
    expect(signedOut.logonScreen, isTrue);
    expect(signedOut.windowsLabel, '未登录 · 管理员未开启安全桌面访问');
    expect(signedOut.waitingForWindows, isTrue);
    // The report alone is a reason to wait, whatever summary the server sends.
    expect(
      device({'windowsLogonScreen': true, 'windowsSecureDesktop': 'view'})
          .waitingForWindows,
      isTrue,
    );
    final inactive = device({'windowsDesktopState': 'inactive'});
    expect(inactive.logonScreen, isFalse);
    expect(inactive.windowsLabel, '无活动会话');
    expect(inactive.waitingForWindows, isTrue);
    // Nothing specific to say about a desktop to choose, or another system.
    expect(
      device({
        'windowsDesktops': [logonScreen(logon: null)],
        'windowsSecureDesktop': 'granted',
      }).windowsLabel,
      isNull,
    );
    expect(
      Device.fromJson({
        ...mac,
        'windowsLogonScreen': true,
        'windowsDesktopState': 'inactive',
      }).windowsLabel,
      isNull,
    );
  });

  test('a sign-in is followed only from a device\'s single logon screen', () {
    Device device(List<Object?> desktops, [String grant = 'granted']) =>
        Device.fromJson({
          ...mac,
          'os': 'windows',
          'windowsSecureDesktop': grant,
          'windowsDesktops': desktops,
        });
    final alone = device([logonScreen()]);
    expect(WindowsHandoff.refusal(alone, alone.desktops.single), isNull);
    expect(WindowsHandoff.refusal(alone, null), 'no_desktop');
    // A second listed desktop, such as an RDP session that has just closed.
    final two = device([
      logonScreen(),
      {...lockedConsole(number: 2), 'transport': 'rdp'},
    ]);
    expect(WindowsHandoff.refusal(two, two.desktops.first), 'desktops=2');
    expect(WindowsHandoff.refusal(two, two.desktops.last), 'not_logon_screen');
    final denied = device([logonScreen()], 'policy');
    expect(
      WindowsHandoff.refusal(denied, denied.desktops.single),
      'not_eligible',
    );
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

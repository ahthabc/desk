import 'package:desk_app/desk_session.dart';
import 'package:desk_app/local_device_card.dart';
import 'package:desk_app/login_startup.dart';
import 'package:desk_app/workspace.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

class _Account extends DeskSession {
  _Account(LocalDevice device) : super(localDevice: device);

  @override
  String get username => 'sam';
  @override
  String get origin => 'https://desk.example.org';
  @override
  Future<List<Device>> devices() async => [];
}

class _Device extends LocalDevice {
  _Device() {
    id = '04' * 16;
    state = 'active';
    online = true;
    worker = 'ready';
  }

  @override
  Future<void> setUnattended() async {
    unattended = true;
    allowed = true;
    notifyListeners();
  }

  @override
  void allow(bool value) {
    unattended = false;
    allowed = value;
    if (!value) connectedUsername = null;
    notifyListeners();
  }

  void connect() {
    connectedUsername = 'alice';
    notifyListeners();
  }
}

void main() {
  late _Device device;
  late _Account account;
  setUp(() {
    device = _Device();
    account = _Account(device);
  });
  tearDown(() => account.dispose());

  Future<void> tap(WidgetTester tester, String text) async {
    final target = find.text(text);
    await tester.ensureVisible(target);
    await tester.tap(target);
    await tester.pumpAndSettle();
  }

  Future<void> open(WidgetTester tester) async {
    tester.view.physicalSize = const Size(540, 440);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: ListenableBuilder(
            listenable: device,
            builder: (_, _) => LocalDeviceCard(device: device, onRetry: () {}),
          ),
        ),
      ),
    );
    await tester.tap(find.byTooltip('设置远控模式'));
    await tester.pumpAndSettle();
  }

  testWidgets(
    'RDP disconnect keeps local preference but reports the lost session',
    (tester) async {
      await device.setUnattended();
      device.windowsSession = 'rdp';
      await open(tester);
      await tap(tester, '取消');
      expect(find.text('RDP 桌面'), findsOneWidget);
      device.windowsSession = 'disconnected';
      device.worker = 'offline';
      await device.setUnattended();
      await tester.pumpAndSettle();
      expect(find.textContaining('Windows 会话已断开'), findsOneWidget);
      expect(find.text('RDP 桌面'), findsNothing);
    },
  );

  testWidgets('display retries are visible while unattended mode stays on', (
    tester,
  ) async {
    await device.setUnattended();
    device.worker = 'display_pending';
    await open(tester);
    await tap(tester, '取消');
    expect(find.textContaining('主显示器'), findsOneWidget);
    expect(find.textContaining('自动重试'), findsOneWidget);
    expect(device.unattended, isTrue);
  });

  testWidgets('existing and future grants require explicit local opt-in', (
    tester,
  ) async {
    await open(tester);
    await tap(tester, '无人值守');
    expect(find.textContaining('今后新增授权'), findsOneWidget);
    expect(find.textContaining('仅查看或完全控制'), findsOneWidget);
    expect(find.byType(TextField), findsNothing);
    expect(device.allowed, isFalse);
    await tap(tester, '取消');
    expect(device.unattended, isFalse);
    await tester.tap(find.byTooltip('设置远控模式'));
    await tester.pumpAndSettle();
    await tap(tester, '无人值守');
    await tap(tester, '确认开启无人值守');
    expect(device.unattended, isTrue);
    await tester.tap(find.byTooltip('设置远控模式'));
    await tester.pumpAndSettle();
    await tap(tester, '远程协助');
    await tap(tester, '保存');
    expect(device.unattended, isFalse);
    expect(device.allowed, isTrue);
    await tester.tap(find.byType(Switch));
    await tester.pumpAndSettle();
    expect(device.allowed, isFalse);
  });

  testWidgets('pending and new incoming session block opt-in', (tester) async {
    device.allow(true);
    device.state = 'pending';
    await open(tester);
    await tap(tester, '无人值守');
    expect(
      tester
          .widget<FilledButton>(find.widgetWithText(FilledButton, '确认开启无人值守'))
          .onPressed,
      isNull,
    );
    device.connect();

    await tester.pumpAndSettle();
    expect(find.text('确认开启无人值守'), findsNothing);
    expect(find.textContaining('alice'), findsOneWidget);
    await tap(tester, '断开并关闭远控');
    expect(device.allowed, isFalse);
  });

  for (final platform in [TargetPlatform.macOS, TargetPlatform.windows]) {
    testWidgets(
      '$platform tray reflects live access, requires consent and stops an active session',
      (tester) async {
        debugDefaultTargetPlatformOverride = platform;
        addTearDown(() => debugDefaultTargetPlatformOverride = null);
        const channel = MethodChannel('desk/menu');
        final messenger = tester.binding.defaultBinaryMessenger;
        Map? status;
        messenger.setMockMethodCallHandler(channel, (call) async {
          expect(call.method, 'status');
          status = call.arguments as Map?;
          return null;
        });
        Future<void> menu(String action) async {
          await messenger.handlePlatformMessage(
            channel.name,
            channel.codec.encodeMethodCall(MethodCall(action)),
            (_) {},
          );
          await tester.pumpAndSettle();
        }

        await tester.pumpWidget(
          MaterialApp(
            home: Workspace(
              account: account,
              createRemote: () => fail('unexpected connection'),
            ),
          ),
        );
        await tester.pumpAndSettle();
        expect(status?['online'], isTrue);
        expect(status?['mode'], '禁止远控');
        await menu('settings');
        expect(find.byType(LoginStartupSetting), findsOneWidget);
        await menu('mode');
        await tap(tester, '无人值守');
        expect(device.allowed, isFalse);
        await tap(tester, '确认开启无人值守');
        expect(status?['mode'], '无人值守');
        device.connect();
        expect(status?['visitor'], 'alice');
        await menu('stop');
        expect(device.allowed, isFalse);
        expect(status?['visitor'], isNull);
        device.allow(true);
        await menu('stop');
        expect(device.allowed, isTrue, reason: 'ignore a stale disconnect');
        await tester.pumpWidget(const SizedBox());
        expect(status, isNull);
      },
    );
  }
  testWidgets('settings disable startup changes but still expose stop', (
    tester,
  ) async {
    tester.view.physicalSize = const Size(500, 460);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    device.allow(true);
    await tester.pumpWidget(
      MaterialApp(
        home: Workspace(
          account: account,
          createRemote: () => fail('unexpected connection'),
        ),
      ),
    );
    await tester.pumpAndSettle();
    await tap(tester, '设置');
    final startup = find.byType(LoginStartupSetting);
    expect(tester.widget<LoginStartupSetting>(startup).enabled, isTrue);
    device.connect();
    await tester.pumpAndSettle();
    expect(find.textContaining('alice'), findsOneWidget);
    expect(tester.widget<LoginStartupSetting>(startup).enabled, isFalse);
    await tap(tester, '断开并关闭远控');
    expect(device.allowed, isFalse);
    expect(find.textContaining('alice'), findsNothing);
    await tester.pumpWidget(const SizedBox());
  });
}

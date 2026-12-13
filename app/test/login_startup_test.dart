import 'dart:io';

import 'package:desk_app/login_startup.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

void main() {
  const channel = MethodChannel('desk/login-startup');
  late List<String> methods;
  late String status;
  late bool fail;

  setUp(() {
    methods = [];
    status = 'disabled';
    fail = false;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(channel, (call) async {
          methods.add(call.method);
          if (call.method == 'status') return status;
          if (fail) throw PlatformException(code: 'rejected');
          if (call.method == 'enable') status = 'enabled';
          if (call.method == 'disable') status = 'disabled';
          return status;
        });
  });

  Future<void> show(WidgetTester tester, {bool enabled = true}) async {
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(body: LoginStartupSetting(enabled: enabled)),
      ),
    );
    await tester.pumpAndSettle();
  }

  testWidgets(
    'observing status never changes a login item; toggles are explicit',
    (tester) async {
      await show(tester);
      expect(methods, ['status']);
      final toggle = find.byType(Switch);
      expect(tester.widget<Switch>(toggle).value, isFalse);
      await tester.tap(toggle);
      await tester.pumpAndSettle();
      expect(tester.widget<Switch>(toggle).value, isTrue);
      await tester.tap(toggle);
      await tester.pumpAndSettle();
      expect(tester.widget<Switch>(toggle).value, isFalse);
      expect(methods.where((m) => m != 'status'), ['enable', 'disable']);
    },
  );

  testWidgets(
    'a failed change refreshes the system state and reports failure',
    (tester) async {
      status = 'enabled';
      fail = true;
      await show(tester);
      await tester.tap(find.byType(Switch));
      await tester.pumpAndSettle();
      expect(tester.widget<Switch>(find.byType(Switch)).value, isTrue);
      expect(find.textContaining('无法更改'), findsOneWidget);
      expect(methods, ['status', 'disable', 'status']);
    },
  );

  testWidgets('approval pending is not enabled and is revocable', (
    tester,
  ) async {
    status = 'pending';
    await show(tester);
    expect(find.textContaining('等待系统批准'), findsOneWidget);
    expect(methods, ['status']);
    await tester.tap(find.text('取消申请'));
    await tester.pumpAndSettle();
    expect(status, 'disabled');
    expect(methods, contains('disable'));
  });

  testWidgets(
    'returning from settings reads approval without registering again',
    (tester) async {
      status = 'pending';
      await show(tester);
      await tester.tap(find.text('打开登录项'));
      await tester.pumpAndSettle();
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
      status = 'enabled';
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
      await tester.pumpAndSettle();
      expect(tester.widget<Switch>(find.byType(Switch)).value, isTrue);
      expect(methods, ['status', 'openSettings', 'status']);
    },
  );

  testWidgets('a missing native handler never appears enabled', (tester) async {
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      channel,
      (_) async => throw MissingPluginException(),
    );
    await show(tester);
    expect(find.textContaining('无法读取启动项'), findsOneWidget);
    expect(tester.widget<Switch>(find.byType(Switch)).value, isFalse);
    expect(tester.widget<Switch>(find.byType(Switch)).onChanged, isNull);
  });

  testWidgets('do not allow changes while busy or unsupported', (tester) async {
    status = 'enabled';
    await show(tester, enabled: false);
    expect(tester.widget<Switch>(find.byType(Switch)).onChanged, isNull);
    await tester.pumpWidget(const SizedBox());
    status = 'anotherVersion';
    await show(tester);
    expect(tester.widget<Switch>(find.byType(Switch)).onChanged, isNull);
    expect(methods, ['status', 'status']);
  });

  test('XDG startup only manages a matching package entry', () async {
    if (Platform.isWindows) return;
    final root = await Directory.systemTemp.createTemp('desk-startup-test');
    addTearDown(() => root.delete(recursive: true));
    final desktop = await File('${root.path}/desk-app.desktop').create();
    final item = LinuxLoginItem(root.path, desktop.path);
    expect(await item.invoke('status'), 'disabled');
    expect(await item.link.parent.exists(), isFalse);
    expect(await item.invoke('enable'), 'enabled');
    expect(await item.link.target(), desktop.path);
    expect(await item.invoke('disable'), 'disabled');
    final other = File(item.link.path);
    await other.writeAsString('foreign');
    expect(await item.invoke('enable'), 'conflict');
    expect(await item.invoke('disable'), 'conflict');
    expect(await other.readAsString(), 'foreign');
    await other.delete();
    await item.link.create('${root.path}/another');
    expect(await item.invoke('disable'), 'conflict');
    expect(await item.link.target(), '${root.path}/another');
  });
}

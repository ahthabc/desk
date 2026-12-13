import 'package:desk_app/windows_display.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

void main() {
  testWidgets('local confirmation, cancellation and scoped removal', (t) async {
    final calls = <String>[];
    var state = 'absent';
    await t.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: WindowsDisplaySetting(
            enabled: true,
            invoke: (verb) async {
              calls.add(verb);
              if (verb == 'install') state = 'ready';
              if (verb == 'remove') state = 'absent';
              return state;
            },
          ),
        ),
      ),
    );
    await t.pumpAndSettle();
    expect(calls, ['status']);
    await t.tap(find.text('添加虚拟显示器'));
    await t.pumpAndSettle();
    await t.tap(find.text('取消'));
    await t.pumpAndSettle();
    expect(calls, ['status']);
    await t.tap(find.text('添加虚拟显示器'));
    await t.pumpAndSettle();
    await t.tap(find.text('下载并安装'));
    await t.pumpAndSettle();
    expect(find.text('移除虚拟显示器'), findsOneWidget);
    await t.tap(find.text('移除虚拟显示器'));
    await t.pumpAndSettle();
    await t.tap(find.text('确认移除'));
    await t.pumpAndSettle();
    expect(calls.where((v) => v != 'status'), ['install', 'remove']);
  });
  testWidgets('viewing a remote session never permits changing drivers', (
    t,
  ) async {
    await t.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: WindowsDisplaySetting(
            enabled: false,
            invoke: (v) async {
              expect(v, 'status');
              return 'absent';
            },
          ),
        ),
      ),
    );
    await t.pumpAndSettle();
    await t.tap(find.text('添加虚拟显示器'));
    await t.pumpAndSettle();
    expect(find.text('下载并安装'), findsNothing);
  });
}

import 'dart:convert';
import 'dart:io';

import 'package:desk_app/design.dart';
import 'package:desk_app/windows_display.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

/// Runs the settings on [answer] and gives the words it sent to desk-agent.
Future<List<List<String>>> _asked(
  WidgetTester t, {
  required ProcessResult Function(List<String> words) answer,
}) async {
  final previous = displayAgentRun;
  final asked = <List<String>>[];
  displayAgentRun = (executable, arguments) async {
    expect(executable, endsWith(r'\desk-agent.exe'));
    asked.add(arguments);
    return answer(arguments);
  };
  addTearDown(() => displayAgentRun = previous);
  await t.pumpWidget(
    const MaterialApp(
      home: Scaffold(body: WindowsDisplaySetting(enabled: true)),
    ),
  );
  await t.pumpAndSettle();
  return asked;
}

/// What the settings say went wrong, or nothing.
String? _notice(WidgetTester t) {
  final finder = find.byType(Notice);
  return finder.evaluate().isEmpty ? null : t.widget<Notice>(finder).text;
}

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

  testWidgets(
    'the settings give desk-agent display and the action, nothing else',
    (t) async {
      // The agent used to wait for a third word here, and answered nothing.
      final asked = await _asked(
        t,
        answer: (_) => ProcessResult(0, 0, 'ready\n', ''),
      );
      expect(asked, [
        ['display', 'status'],
      ]);
      expect(find.textContaining('虚拟显示驱动已启动'), findsOneWidget);
      expect(_notice(t), isNull);
    },
  );

  testWidgets('a refusal from desk-agent is shown with its reason', (t) async {
    await _asked(
      t,
      answer: (_) =>
          ProcessResult(0, 1, '', 'Error: cannot enumerate display devices\n'),
    );
    expect(
      find.text('无法读取显示设备：cannot enumerate display devices'),
      findsOneWidget,
    );
    expect(find.text('无法读取显示设备，请检查 Desk 安装。'), findsNothing);
    expect(find.text('未确认虚拟显示器状态。'), findsOneWidget);
  });

  testWidgets('declined administrator consent is reported as that', (t) async {
    await _asked(
      t,
      answer: (words) => words[1] == 'status'
          ? ProcessResult(0, 0, 'absent', '')
          : ProcessResult(0, 1, '', 'Error: 已取消管理员确认'),
    );
    await t.tap(find.text('添加虚拟显示器'));
    await t.pumpAndSettle();
    await t.tap(find.text('下载并安装'));
    await t.pumpAndSettle();
    expect(find.text('操作未完成：已取消管理员确认'), findsOneWidget);
  });

  // The real program, when a built one is named: the same words, end to end.
  final agent = Platform.environment['DESK_TEST_AGENT'];
  testWidgets('the built desk-agent answers the words the settings send', (
    t,
  ) async {
    final previous = displayAgentRun;
    displayAgentRun = (_, arguments) => Process.run(
      agent!,
      arguments,
      stdoutEncoding: utf8,
      stderrEncoding: utf8,
    );
    addTearDown(() => displayAgentRun = previous);
    await t.runAsync(() async {
      await t.pumpWidget(
        const MaterialApp(
          home: Scaffold(body: WindowsDisplaySetting(enabled: true)),
        ),
      );
      for (
        var i = 0;
        i < 50 && find.text('正在处理显示设备…').evaluate().isNotEmpty;
        i++
      ) {
        await Future<void>.delayed(const Duration(milliseconds: 100));
        await t.pump();
      }
    });
    await t.pumpAndSettle();
    expect(find.text('正在处理显示设备…'), findsNothing);
    expect(_notice(t), isNull);
  }, skip: agent == null || !Platform.isWindows);
}

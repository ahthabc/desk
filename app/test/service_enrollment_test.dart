import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:desk_app/service_enrollment.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

const origin = 'https://desk.example:8443';
final ca = Uint8List.fromList(
  utf8.encode('-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n'),
);

/// Stands in for desk-agent: records every call and answers as told.
class _Agent {
  final calls = <(List<String> args, Uint8List? ca)>[];
  ProcessResult Function(List<String> args) answer = running;

  static ProcessResult ok([String out = '']) => ProcessResult(0, 0, out, '');
  static ProcessResult failed(String err) => ProcessResult(0, 1, '', err);
  static ProcessResult running(List<String> args) =>
      args.first == 'service-status' ? ok('installed=1 running=1\r\n') : ok();

  Future<ProcessResult> invoke(List<String> args, Uint8List? ca) async {
    calls.add((List.of(args), ca));
    return answer(args);
  }

  /// The calls that ask for an administrator's consent.
  List<(List<String> args, Uint8List? ca)> get actions => [
    for (final call in calls)
      if (call.$1.first != 'service-status') call,
  ];
}

/// One call to desk-agent: its arguments, then the CA it was handed.
void expectCall(
  (List<String>, Uint8List?) call,
  List<String> args,
  Uint8List? ca,
) {
  expect(call.$1, args);
  expect(call.$2, ca);
}

void main() {
  Future<_Agent> pump(
    WidgetTester tester, {
    required String? server,
    Uint8List? ca,
    VoidCallback? onChanged,
  }) async {
    final agent = _Agent();
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: ServiceEnrollment(
            server: server,
            ca: ca,
            invoke: agent.invoke,
            onChanged: onChanged,
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    expect(agent.calls, hasLength(1));
    expectCall(agent.calls.single, ['service-status'], null);
    agent.calls.clear();
    return agent;
  }

  /// Presses a button on the page, then confirms in the dialog it opens.
  Future<void> confirm(WidgetTester tester, String button, String title) async {
    await tester.tap(find.text(button));
    await tester.pumpAndSettle();
    expect(find.textContaining('Windows 将请求管理员确认'), findsOneWidget);
    await tester.tap(find.widgetWithText(FilledButton, title));
    await tester.pumpAndSettle();
  }

  testWidgets('a running service is enrolled to the server with its CA', (
    tester,
  ) async {
    final agent = await pump(tester, server: origin, ca: ca);
    expect(find.textContaining('系统服务运行中'), findsOneWidget);
    expect(find.text('重新入网'), findsOneWidget);
    expect(find.text('查看状态'), findsOneWidget);
    expect(find.text('退网'), findsOneWidget);
    expect(agent.actions, isEmpty);

    await tester.tap(find.text('重新入网'));
    await tester.pumpAndSettle();
    expect(find.textContaining('列出服务器和 CA 证书'), findsOneWidget);
    expect(find.textContaining('需要入网令牌时请改用命令行'), findsOneWidget);
    // Nothing runs before the confirmation.
    expect(agent.actions, isEmpty);
    await tester.tap(find.widgetWithText(FilledButton, '入网'));
    await tester.pumpAndSettle();
    expect(agent.actions, hasLength(1));
    expectCall(agent.actions.single, [
      'enroll',
      '--gui',
      '--server',
      origin,
    ], ca);
    expect(find.textContaining('入网请求已完成'), findsOneWidget);
    expect(find.textContaining('操作未完成'), findsNothing);
    // After every action the service is asked again, without any prompt.
    expectCall(agent.calls.last, ['service-status'], null);

    // A confirmation that is cancelled runs nothing.
    await tester.tap(find.text('退网'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    expect(agent.actions, hasLength(1));

    await confirm(tester, '退网', '退网');
    expect(find.text('本机已退网。'), findsOneWidget);
    await confirm(tester, '查看状态', '查看状态');
    expect(agent.actions.skip(1).map((call) => call.$1).toList(), [
      ['unenroll', '--gui'],
      ['status', '--gui'],
    ]);
    expect(find.textContaining('状态显示在弹出的管理员窗口'), findsOneWidget);
    // The CA belongs to the one action that names a server.
    expect(agent.actions.skip(1).every((call) => call.$2 == null), isTrue);
  });

  testWidgets('the client is told when the service is enrolled or removed', (
    tester,
  ) async {
    var changes = 0;
    final agent = await pump(
      tester,
      server: origin,
      ca: ca,
      onChanged: () => changes++,
    );
    await confirm(tester, '重新入网', '入网');
    expect(changes, 1);

    // A confirmation that is cancelled runs nothing and tells nobody.
    await tester.tap(find.text('退网'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    expect(changes, 1);
    // Nor does a step that did not happen.
    agent.answer = (args) => args.first == 'service-status'
        ? _Agent.ok('installed=1 running=1\r\n')
        : _Agent.failed('已取消，本机没有改动。\n');
    await confirm(tester, '退网', '退网');
    expect(find.text('已取消，本机没有改动。'), findsOneWidget);
    expect(changes, 1);
  });

  testWidgets(
    'a status that also says whether the service is enrolled is read',
    (tester) async {
      final agent = _Agent();
      agent.answer = (args) => args.first == 'service-status'
          ? _Agent.ok('installed=1 running=1 enrolled=1\r\n')
          : _Agent.ok();
      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: ServiceEnrollment(
              server: origin,
              ca: ca,
              invoke: agent.invoke,
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();
      // The client reads that last field to step aside for an enrolled service.
      expect(find.textContaining('系统服务运行中'), findsOneWidget);
      expect(find.text('重新入网'), findsOneWidget);
    },
  );

  testWidgets('an installed service that is stopped offers to enroll', (
    tester,
  ) async {
    final agent = _Agent()
      ..answer = (args) => args.first == 'service-status'
          ? _Agent.ok('installed=1 running=0\n')
          : _Agent.ok();
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: ServiceEnrollment(
            server: origin,
            ca: null,
            invoke: agent.invoke,
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.textContaining('系统服务已安装，当前没有运行'), findsOneWidget);
    expect(find.text('入网'), findsOneWidget);
    expect(find.text('重新入网'), findsNothing);
  });

  testWidgets('a refusal is shown in desk-agent own words', (tester) async {
    final agent = await pump(tester, server: origin);
    agent.answer = (args) => args.first == 'service-status'
        ? _Agent.running(args)
        : _Agent.failed('Error: 请使用管理员账户登录 Windows 后再操作\r\n');
    await confirm(tester, '重新入网', '入网');
    expect(find.text('请使用管理员账户登录 Windows 后再操作'), findsOneWidget);
    expect(find.textContaining('入网请求已完成'), findsNothing);
  });

  testWidgets('a silent failure still points at the window that explains it', (
    tester,
  ) async {
    final agent = await pump(tester, server: origin);
    agent.answer = (args) => args.first == 'service-status'
        ? _Agent.running(args)
        : _Agent.failed('');
    await confirm(tester, '重新入网', '入网');
    expect(find.text('操作未完成，请看弹出的管理员窗口。'), findsOneWidget);
  });

  testWidgets('without a system service there is nothing to enroll', (
    tester,
  ) async {
    final agent = _Agent()
      ..answer = (args) => args.first == 'service-status'
          ? _Agent.ok('installed=0 running=0\n')
          : _Agent.ok();
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: ServiceEnrollment(
            server: origin,
            ca: null,
            invoke: agent.invoke,
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.textContaining('没有安装 Desk 系统服务'), findsOneWidget);
    expect(find.textContaining('要在登录界面和锁屏上'), findsOneWidget);
    expect(find.text('入网'), findsNothing);
    expect(find.text('查看状态'), findsNothing);
    expect(find.text('退网'), findsNothing);
  });

  testWidgets('a server that is not an address keeps every action off', (
    tester,
  ) async {
    final agent = await pump(tester, server: null, ca: ca);
    expect(find.text('请先填写正确的 HTTPS 服务器地址。'), findsOneWidget);
    expect(
      tester
          .widget<FilledButton>(find.widgetWithText(FilledButton, '重新入网'))
          .onPressed,
      isNull,
    );
    for (final title in ['查看状态', '退网']) {
      expect(
        tester
            .widget<OutlinedButton>(find.widgetWithText(OutlinedButton, title))
            .onPressed,
        isNull,
        reason: title,
      );
    }
    // A CA on its own is not a server to enroll to.
    await tester.tap(find.text('重新入网'));
    await tester.tap(find.text('查看状态'));
    await tester.pumpAndSettle();
    expect(agent.actions, isEmpty);
    expect(find.text('取消'), findsNothing);
  });

  testWidgets('an unreadable service status says so and offers nothing', (
    tester,
  ) async {
    final agent = _Agent()
      ..answer = (_) => throw const ProcessException('desk-agent', []);
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: ServiceEnrollment(
            server: origin,
            ca: null,
            invoke: agent.invoke,
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.textContaining('无法读取系统服务状态'), findsOneWidget);
    expect(find.text('重新入网'), findsNothing);
    expect(find.text('查看状态'), findsNothing);
  });

  testWidgets('an answer that only looks like a status is not one', (
    tester,
  ) async {
    // desk-agent's error text names the service too; it must not count.
    final agent = _Agent()
      ..answer = (_) => _Agent.failed('Error: installed=1 running=1\r\n');
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: ServiceEnrollment(
            server: origin,
            ca: null,
            invoke: agent.invoke,
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.textContaining('无法读取系统服务状态'), findsOneWidget);
    expect(find.text('重新入网'), findsNothing);
  });

  testWidgets('a status with a nonzero exit code is not one either', (
    tester,
  ) async {
    final agent = _Agent()
      ..answer = (_) => _Agent.failed('installed=1 running=1\n');
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: ServiceEnrollment(
            server: origin,
            ca: null,
            invoke: agent.invoke,
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.textContaining('无法读取系统服务状态'), findsOneWidget);
  });
}

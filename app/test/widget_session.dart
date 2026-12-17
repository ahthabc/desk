// Invoked by test_widget_session.py with disposable loopback credentials.
import 'dart:convert';
import 'dart:ffi' show DynamicLibrary;
import 'dart:io';

import 'package:desk_app/bridge.dart';
import 'package:desk_app/desk_app.dart';
import 'package:desk_app/desk_session.dart';
import 'package:desk_app/design.dart';
import 'package:desk_app/server_trust.dart';
import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

class _LoopbackBinding extends AutomatedTestWidgetsFlutterBinding {
  @override
  bool get overrideHttpClient => false;
}

Future<String> _code(String secret) async {
  final helper = await Process.start(
    Platform.environment['DESK_TEST_PYTHON']!,
    ['tool/test_widget_session.py', '--totp'],
  );
  helper.stdin.writeln(secret);
  await helper.stdin.close();
  final code = await helper.stdout.transform(utf8.decoder).join();
  expect(await helper.exitCode, 0);
  return code.trim();
}

void main() {
  _LoopbackBinding();
  testWidgets('desktop UI signs in and controls only permitted sessions', (
    tester,
  ) async {
    final env = Platform.environment;
    final origin = serverOrigin(env['DESK_TEST_ORIGIN']!);
    expect(Uri.parse(origin).host, '127.0.0.1');
    FlutterSecureStorage.setMockInitialValues({});
    // The server's CA is trusted the way a user does it: kept with the
    // connection settings before any sign-in. Nothing is injected here, so the
    // sign-in requests, the signaling session and the local helper each have
    // to find it there.
    await ServerTrust(ServerTrust.standardProfile).set(
      origin,
      ServerCa.fromFile('cert.pem', utf8.encode(env['DESK_TEST_CA']!)),
    );
    final local = LocalDevice(
      launch: () => Process.start(env['DESK_TEST_AGENT']!, ['desktop']),
    );
    final account = DeskSession(localDevice: local);
    addTearDown(account.dispose);
    final library = DynamicLibrary.open(env['DESK_TEST_LIB']!);
    late NativeRemote remote;
    var marks = 0;
    var retired = 0;
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      const MethodChannel('desk/texture'),
      (method) async {
        switch (method.method) {
          case 'create':
            return 11;
          case 'mark':
            marks++;
          case 'dispose':
            retired++;
        }
        return null;
      },
    );
    // Advance both the UI timer and the OS event loop used by HTTPS and FFI.
    Future<void> waitUntil(bool Function() ready, Object target) async {
      final timer = Stopwatch()..start();
      while (!ready()) {
        final notice = find.byType(Notice);
        if (notice.evaluate().isNotEmpty) {
          fail(tester.widget<Notice>(notice).text);
        }
        if (timer.elapsed.inSeconds >= 12) {
          fail('Timed out waiting for $target');
        }
        if (find.text('会话已结束').evaluate().isNotEmpty) {
          fail('Unexpected session end (${remote.value.reason})');
        }
        await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 10)),
        );
        await tester.pump(const Duration(milliseconds: 16));
      }
    }

    Future<void> waitFor(Finder target) =>
        waitUntil(() => target.evaluate().isNotEmpty, target);

    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(1200, 900);
    addTearDown(tester.view.reset);
    await tester.pumpWidget(
      DeskApp(
        account: account,
        createRemote: () => remote = NativeRemote(
          load: () => library,
          caFor: ServerTrust.standardCa,
        ),
      ),
    );
    await tester.pumpAndSettle();
    final fields = find.byType(TextField);
    await tester.enterText(fields.at(0), origin);
    await tester.enterText(fields.at(1), 'alice');
    await tester.enterText(fields.at(2), env['DESK_TEST_PASSWORD']!);
    await tester.tap(find.text('登录'));
    await waitFor(find.text('绑定并登录'));
    final code = await tester.runAsync(() => _code(account.challenge!.secret!));
    await tester.enterText(fields.last, code!);
    await tester.tap(find.text('绑定并登录'));
    await waitFor(find.text('4 在线  /  共 4 台'));
    // The server never approves this local device, so the real helper cannot
    // activate capture or request OS permissions. Synchronize with the admin
    // inventory checks in the parent process before changing each state.
    await waitUntil(() => local.online || local.error != null, 'local WSS');
    expect(local.error, isNull);
    expect(local.state, 'pending');
    expect(local.allowed, isFalse);
    for (final step in ['registered', 'enabled', 'disabled']) {
      final allowed = step == 'enabled';
      if (step != 'registered') {
        await tester.tap(find.byType(Switch));
        await waitUntil(() => local.allowed == allowed, step);
      }
      final ack = File('${env['DESK_TEST_SYNC']}/$step');
      await waitUntil(ack.existsSync, 'admin confirmed $step');
      expect(ack.readAsStringSync(), local.id);
      expect(local.online, isTrue);
    }
    expect(find.text('hidden'), findsNothing);
    expect(find.text('仅查看'), findsOneWidget);
    expect(find.text('完全控制'), findsNWidgets(3));

    // Try issuing directly without selecting a device. Never print a grant.
    final hidden = Device.fromJson({
      'id': env['DESK_TEST_HIDDEN'],
      'name': 'hidden',
      'permission': 'control',
    });
    String? error;
    account
        .issue(hidden, '01' * 32, '')
        .then((reply) => error = reply['error'] ?? '');
    await waitUntil(() => error != null, 'ticket denial');
    expect(error, 'NOT_AUTHORIZED');

    final frame = find.byType(Texture);
    for (final mode in ['view', 'pause', 'switch', 'relay']) {
      await tester.enterText(fields.first, mode);
      await tester.pump();
      final before = marks;
      await tester.tap(find.text('连接'));
      if (mode == 'switch') {
        final rdp = find.text('RDP · 会话 1');
        await waitFor(rdp);
        await tester.pumpAndSettle();
        expect(find.text('本地控制台 · 会话 3'), findsOneWidget);
        await tester.tap(rdp);
        await waitUntil(
          () => find.text('选择 Windows 桌面').evaluate().isEmpty,
          'desktop chooser closing',
        );
      }
      await waitFor(frame);
      expect(marks, greaterThan(before));
      expect(find.text(mode), findsOneWidget);
      if (mode == 'switch') {
        expect(find.text('RDP · 会话 1'), findsOneWidget);
      }
      expect(find.text(mode == 'relay' ? '中继' : '直连'), findsOneWidget);
      expect(find.text(mode == 'view' ? '仅查看' : '完全控制'), findsOneWidget);
      expect(remote.value.canControl, mode != 'view');
      final generation = remote.value.generation;
      final initial = marks;
      // The synthetic backend verifies the exact sequence of accepted events.
      Focus.of(tester.element(frame)).requestFocus();
      await tester.pump();
      switch (mode) {
        case 'view':
          await tester.tap(frame, kind: PointerDeviceKind.mouse);
          await tester.sendKeyEvent(LogicalKeyboardKey.keyA);
        case 'pause':
          await tester.sendEventToBinding(
            PointerHoverEvent(position: tester.getCenter(frame)),
          );
          await waitFor(find.text('画面已暂停'));
          expect(find.textContaining('安全桌面'), findsOneWidget);
          expect(frame, findsNothing);
          await tester.sendKeyEvent(LogicalKeyboardKey.keyA);
          await waitFor(frame);
          expect(remote.value.generation, greaterThan(generation));
          expect(marks, greaterThan(initial));
        case 'switch':
          await tester.sendEventToBinding(
            PointerHoverEvent(position: tester.getCenter(frame)),
          );
          await waitFor(find.text('会话已结束'));
          expect(find.textContaining('用户已切换'), findsOneWidget);
          expect(frame, findsNothing);
          await tester.sendKeyEvent(LogicalKeyboardKey.keyA);
        case 'relay':
          await tester.sendKeyEvent(LogicalKeyboardKey.keyA);
          await waitUntil(() => marks > initial, 'new relay frame');
      }
      await tester.tap(find.text(mode == 'switch' ? '返回设备列表' : '断开'));
      await tester.pump();
      await waitFor(find.text('我的设备'));
      await waitFor(find.textContaining('共 4 台'));
    }
    expect(retired, 4);
    await tester.tap(find.text('设置'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('退出登录'));
    await waitFor(find.text('登录'));
    expect(account.signedIn, isFalse);
    expect(local.online, isFalse);
    await tester.pumpWidget(const SizedBox());
  });
}

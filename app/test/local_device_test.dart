import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:desk_app/desk_app.dart';
import 'package:desk_app/desk_session.dart';
import 'package:desk_app/local_device_card.dart';
import 'package:desk_app/server_trust.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:material_ui/material_ui.dart';

import 'fixtures.dart';
import 'remote_test.dart' show FakeRemote;

final _receipt = {
  'deviceId': mac['id'],
  'state': 'pending',
  'keyId': '01' * 8,
  'ticketPublicKey': '12' * 32,
};

class _Input implements IOSink {
  _Input(this.onLine);
  final void Function(Json) onLine;

  @override
  void writeln([Object? obj = '']) => onLine(jsonDecode(obj as String));

  @override
  Future<void> get done => Future.value();

  @override
  Future<void> close() => Future.value();

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Agent implements Process {
  final _output = StreamController<List<int>>();
  final _exit = Completer<int>();
  final commands = <Json>[];
  String state = 'pending';
  bool allowed = false;
  bool acknowledge = true;
  bool unattended = false;
  int? requestId;
  String? connected;

  void _send(Json event) => _output.add(utf8.encode('${jsonEncode(event)}\n'));

  void status({
    String worker = 'offline',
    int? dxgiResult,
    bool? online,
    bool? screen,
    bool? ax,
  }) => _send({
    'event': 'status',
    'state': state,
    'online': online ?? state == 'active',
    'allowed': allowed,
    'unattended': unattended,
    'requestId': ?requestId,
    'connectedUsername': ?connected,
    'worker': worker,
    'dxgiResult': ?dxgiResult,
    'macosScreenRecording': ?screen,
    'macosAccessibility': ?ax,
  });

  @override
  late final stdin = _Input((data) {
    commands.add(data);
    switch (data['op']) {
      case 'init':
        _send({'event': 'key', 'publicKey': 'ab' * 32});
      case 'start':
        state = data['state'];
        status();
      case 'allow':
        allowed = data['value'];
        unattended = data['unattended'] == true;
        requestId = data['requestId'];
        if (acknowledge) status();
      case 'stop':
        _output.close();
        _exit.complete(0);
    }
  });

  @override
  Stream<List<int>> get stderr => const Stream.empty();
  @override
  Stream<List<int>> get stdout => _output.stream;
  @override
  Future<int> get exitCode => _exit.future;
  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

void main() {
  setUp(freshStorage);

  late LocalDevice local;
  late DeskSession account;
  late List<_Agent> helpers;

  void install(
    MockClientHandler handle, {
    Future<bool?> Function()? service,
    Future<ProcessResult> Function(String)? serviceMode,
  }) {
    helpers = [];
    local = LocalDevice(
      launch: () async {
        final agent = _Agent();
        helpers.add(agent);
        return agent;
      },
      service: service,
      serviceMode: serviceMode,
    );
    account = DeskSession(localDevice: local, client: MockClient(handle));
    addTearDown(account.dispose);
  }

  Future<void> login(WidgetTester tester, [String server = origin]) async {
    await account.login(server, 'sam', 'pw');
    await tester.pump();
  }

  testWidgets('capture backend follows live Windows frames only', (
    tester,
  ) async {
    install(
      (r) async => switch (r.url.path) {
        '/api/auth/login' => reply(tokens),
        '/api/client/register-device' => reply({
          ..._receipt,
          'state': 'active',
        }),
        _ => fail(r.url.path),
      },
    );
    await login(tester);
    local.allow(true);
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: ListenableBuilder(
            listenable: local,
            builder: (_, _) => LocalDeviceCard(device: local, onRetry: () {}),
          ),
        ),
      ),
    );
    final helper = helpers.single;
    helper.status(worker: 'ready');
    await tester.pumpAndSettle();
    expect(find.textContaining('采集 ·'), findsNothing);
    helper.status(worker: 'ready', dxgiResult: 0);
    await tester.pumpAndSettle();
    expect(find.text('采集 · DXGI'), findsOneWidget);
    helper.status(worker: 'ready', dxgiResult: 0x887a0004);
    await tester.pumpAndSettle();
    expect(find.text('采集 · GDI（DXGI 0x887A0004）'), findsOneWidget);
    helper.status(worker: 'ready');
    await tester.pumpAndSettle();
    expect(find.textContaining('采集 ·'), findsNothing);
    local.stop();
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets(
    'unattended is opt-in, survives refresh, requires a live matching identity and can be revoked',
    (tester) async {
      final owner = 'a' * 32, guest = 'b' * 32;
      var ownerId = owner;
      Future<http.Response> serve(http.Request r) async => switch (r.url.path) {
        '/api/auth/login' => reply(tokens),
        '/api/auth/refresh' => reply(rotated),
        '/api/client/register-device' => reply({
          ..._receipt,
          'state': 'active',
        }),
        '/api/user/info' => reply({'username': 'sam', 'id': ownerId}),
        '/api/auth/logout' => reply({}),
        _ => fail(r.url.path),
      };
      Future<void> restart() async {
        local.stop();
        install(serve);
        await account.restore();
        await tester.pump();
      }

      install(serve);
      await login(tester);
      expect(local.allowed, isFalse);
      helpers.single.status(online: false);
      await tester.pump();
      await local.setUnattended();
      expect(local.modeError, isNotNull);
      expect(local.allowed, isFalse);
      helpers.single.status();
      await tester.pump();
      await local.setUnattended();
      await tester.pump();
      expect(local.unattended, isTrue);
      await restart();
      expect(local.unattended, isTrue);
      expect(helpers.single.commands.last['unattended'], isTrue);
      helpers.single.connected = 'sam';
      helpers.single.status();
      await tester.pump();
      expect(local.connectedUsername, 'sam');
      final count = helpers.single.commands.length;
      await local.setUnattended();
      expect(helpers.single.commands.length, count);
      local.allow(false);
      await tester.pump();
      expect(local.allowed, isFalse);
      await restart();
      expect(local.unattended, isFalse);
      await local.setUnattended();
      await tester.pump();
      ownerId = guest;
      await restart();
      expect(local.allowed, isFalse);
      expect(local.modeError, isNotNull);
      await account.logout();
      await login(tester);
      expect(local.allowed, isFalse);
      local.stop();
    },
  );

  testWidgets(
    'unattended login waits for the network and rechecks the owner after boot',
    (tester) async {
      var offline = false;
      var refreshes = 0;
      Future<http.Response> serve(http.Request r) async {
        if (r.url.path == '/api/auth/refresh') {
          refreshes++;
          if (offline) throw const SocketException('offline');
          return reply(rotated);
        }
        return switch (r.url.path) {
          '/api/auth/login' => reply(tokens),
          '/api/client/register-device' => reply({
            ..._receipt,
            'state': 'active',
          }),
          '/api/user/info' => reply({'username': 'sam', 'id': 'a' * 32}),
          '/api/auth/logout' => reply({}),
          _ => fail(r.url.path),
        };
      }

      install(serve);
      await login(tester);
      await local.setUnattended();
      expect(local.unattended, isTrue);
      local.stop();
      install(serve);
      offline = true;
      await expectLater(account.restore(), throwsA(isA<DeskError>()));
      expect(helpers, isEmpty);
      offline = false;
      await tester.pump(const Duration(seconds: 16));
      expect(refreshes, 2);
      expect(local.unattended, isTrue);
      await account.logout();
      await login(tester);
      expect(local.allowed, isFalse);
      local.stop();
    },
  );

  testWidgets(
    'login starts a private helper per server, refresh leaves it running, logout stops it immediately',
    (tester) async {
      final revoked = Completer<http.Response>();
      var registrations = 0;
      late http.Request registration;
      install((r) async {
        switch (r.url.path) {
          case '/api/auth/login':
            return reply(tokens);
          case '/api/auth/logout':
            return revoked.future;
          case '/api/auth/refresh':
            return reply(rotated);
          case '/api/client/register-device':
            registration = r;
            registrations++;
            return reply(_receipt);
          case '/api/client/devices':
            if (r.headers['Authorization'] == 'Bearer access-1') {
              return reply(null, status: 401);
            }
            return reply({'items': [], 'total': 0});
          default:
            fail(r.url.path);
        }
      });
      await login(tester);
      final r = registration;
      expect(r.method, 'POST');
      expect(r.headers['Authorization'], 'Bearer access-1');
      expect(r.followRedirects, isFalse);
      final body = payload(r);
      expect(
        body.keys,
        unorderedEquals([
          'hostname',
          'os',
          'osVersion',
          'clientVersion',
          'publicKey',
        ]),
      );
      expect(body['publicKey'], 'ab' * 32);
      expect(body['hostname'], local.name);
      expect(utf8.encode(body['osVersion']).length, lessThanOrEqualTo(64));
      final helper = helpers.single;
      final seed = helper.commands.first['seed'];
      expect(seed, matches(RegExp(r'^[0-9a-f]{64}$')));
      expect(helper.commands.first.keys, unorderedEquals(['op', 'seed']));
      expect(helper.commands[1], {
        'op': 'start',
        'server': origin,
        ..._receipt,
      });
      expect(local.allowed, isFalse);
      expect(local.state, 'pending');
      local.allow(true);
      expect(local.allowed, isFalse);
      await tester.pump();
      expect(local.allowed, isTrue);
      await account.devices();
      expect(registrations, 1);
      expect(local.allowed, isTrue);
      expect(await account.issue(Device.fromJson(mac), 'abc', ''), {
        'error': 'NOT_AUTHORIZED',
      });
      final exiting = account.logout();
      expect(helper.commands.last, {'op': 'stop'});
      expect(local.allowed, isFalse);
      revoked.complete(reply(null));
      await exiting;
      await login(tester);
      expect(helpers.last.commands.first['seed'] == seed, isTrue);
      expect(local.allowed, isFalse);
      await account.logout(nextOrigin: 'https://elsewhere.example');
      await login(tester, account.origin);
      expect(helpers.last.commands.first['seed'] == seed, isFalse);
      await account.logout();
    },
  );

  testWidgets(
    'plain legacy 404 alone permits anonymous enrollment and secure receipt reuse on restore',
    (tester) async {
      final paths = <String>[];
      late http.Request enrollment;
      Future<http.Response> serve(http.Request r) async {
        paths.add(r.url.path);
        switch (r.url.path) {
          case '/api/auth/login':
            return reply(tokens);
          case '/api/client/register-device':
            return http.Response('404 page not found', 404);
          case '/api/device/enroll':
            enrollment = r;
            return reply(_receipt);
          case '/api/auth/refresh':
            return reply(rotated);
          default:
            fail(r.url.path);
        }
      }

      install(serve);
      await login(tester);
      expect(enrollment.headers.containsKey('Authorization'), isFalse);
      expect(payload(enrollment).containsKey('token'), isFalse);
      expect(local.id, mac['id']);
      final first = helpers.single;
      local.stop();
      install(serve);
      await account.restore();
      await tester.pump();
      expect(paths, [
        '/api/auth/login',
        '/api/client/register-device',
        '/api/device/enroll',
        '/api/auth/refresh',
      ]);
      expect(
        helpers.single.commands[0]['seed'] == first.commands[0]['seed'],
        isTrue,
      );
      expect(helpers.last.commands[1], first.commands[1]);
      local.stop();
    },
  );

  testWidgets(
    'a forbidden registration can be retried without bypassing auth or rotating the identity',
    (tester) async {
      var count = 0;
      install(
        (r) async => switch (r.url.path) {
          '/api/auth/login' => reply(tokens),
          '/api/client/register-device' =>
            ++count == 1
                ? reply(null, status: 403)
                : reply({..._receipt, 'state': 'disabled'}),
          _ => fail(r.url.path),
        },
      );
      await login(tester);
      expect(local.error, '没有访问权限');
      expect(helpers.single.commands.last['op'], 'stop');
      local.retry(account);
      await tester.pump();
      expect(local.state, 'disabled');
      expect(local.canToggle, isFalse);
      expect(helpers.last.commands, helpers.first.commands);
    },
  );

  testWidgets('an unreadable identity is never silently replaced', (
    tester,
  ) async {
    final key =
        'desk.desktop.device.v1.${base64Url.encode(utf8.encode(origin))}';
    FlutterSecureStorage.setMockInitialValues({key: 'invalid'});
    install(
      (r) async =>
          r.url.path == '/api/auth/login' ? reply(tokens) : fail(r.url.path),
    );
    await login(tester);
    expect(account.signedIn, isTrue);
    expect(helpers, isEmpty);
    expect(local.error, contains('凭据存储'));
    expect(await const FlutterSecureStorage().read(key: key), 'invalid');
  });

  testWidgets(
    'logout during registration cannot start the helper or trigger legacy enrollment',
    (tester) async {
      final result = Completer<http.Response>();
      install(
        (r) async => switch (r.url.path) {
          '/api/auth/login' => reply(tokens),
          '/api/client/register-device' => result.future,
          '/api/auth/logout' => reply(null),
          _ => fail(r.url.path),
        },
      );
      await login(tester);
      await account.logout();
      result.complete(reply(null, status: 404));
      await tester.pump();
      expect(helpers.single.commands.map((c) => c['op']), ['init', 'stop']);
      expect(local.id, isEmpty);
    },
  );

  testWidgets(
    'restore separates local device from remote access, shows approval, permissions and confirmed state',
    (tester) async {
      debugDefaultTargetPlatformOverride = TargetPlatform.macOS;
      addTearDown(() => debugDefaultTargetPlatformOverride = null);
      await session((_) async => reply(tokens)).login(origin, 'sam', 'pw');
      tester.view.physicalSize = const Size(590, 520);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      final devices = [mac, linux];
      install(
        (r) async => switch (r.url.path) {
          '/api/auth/refresh' => reply(rotated),
          '/api/client/register-device' => reply(_receipt),
          '/api/client/devices' => reply({
            'items': devices,
            'total': devices.length,
          }),
          _ => fail(r.url.path),
        },
      );
      await tester.pumpWidget(
        DeskApp(account: account, createRemote: FakeRemote.new),
      );
      await tester.pumpAndSettle();
      final toggle = find.byType(Switch);
      expect(find.text('本机'), findsOneWidget);
      expect(find.text('允许远程控制'), findsOneWidget);
      expect(find.textContaining('尚未连上服务器'), findsOneWidget);
      expect(find.text('Studio'), findsNothing);
      expect(find.text('Server'), findsOneWidget);
      expect(find.text('0 在线  /  共 1 台'), findsOneWidget);
      helpers.single.status(online: true);
      await tester.pumpAndSettle();
      expect(find.textContaining('等待管理员审批'), findsOneWidget);
      expect(tester.widget<Switch>(toggle).value, isFalse);
      await tester.tap(toggle);
      await tester.pumpAndSettle();
      expect(tester.widget<Switch>(toggle).value, isTrue);
      final helper = helpers.single;
      helper.state = 'active';
      helper.status(worker: 'REASON_PERMISSION_NOT_GRANTED');
      await tester.pumpAndSettle();
      expect(find.text('在线'), findsOneWidget);
      expect(find.textContaining('系统设置'), findsOneWidget);
      expect(find.text('屏幕录制 · 未检测'), findsOneWidget);
      helper.status(
        worker: 'REASON_PERMISSION_NOT_GRANTED',
        screen: true,
        ax: false,
      );
      await tester.pumpAndSettle();
      expect(find.text('屏幕录制 · 已授权'), findsOneWidget);
      expect(find.text('辅助功能 · 未授权'), findsOneWidget);
      // A missing permission opens its own pane in System Settings.
      final opened = <Object?>[];
      const settings = MethodChannel('desk/permissions');
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(settings, (
        call,
      ) async {
        expect(call.method, 'open');
        opened.add(call.arguments);
        return null;
      });
      addTearDown(
        () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          settings,
          null,
        ),
      );
      await tester.tap(find.text('屏幕录制 · 已授权'));
      await tester.pump();
      expect(opened, isEmpty);
      await tester.tap(find.text('辅助功能 · 未授权'));
      await tester.pump();
      expect(opened, ['accessibility']);
      helper.status(
        worker: 'REASON_PERMISSION_NOT_GRANTED',
        screen: false,
        ax: true,
      );
      await tester.pumpAndSettle();
      expect(find.text('屏幕录制 · 未授权'), findsOneWidget);
      expect(find.text('辅助功能 · 已授权'), findsOneWidget);
      await tester.tap(find.text('屏幕录制 · 未授权'));
      await tester.pump();
      expect(opened, ['accessibility', 'screenRecording']);
      helper.status(worker: 'ready', screen: true, ax: true);
      await tester.pumpAndSettle();
      expect(find.text('屏幕录制 · 已授权'), findsOneWidget);
      expect(find.text('辅助功能 · 已授权'), findsOneWidget);
      expect(find.textContaining('本机确认'), findsOneWidget);
      await tester.tap(toggle);
      await tester.pumpAndSettle();
      expect(find.text('屏幕录制 · 未检测'), findsOneWidget);
      expect(find.text('辅助功能 · 未检测'), findsOneWidget);
      expect(tester.widget<Switch>(toggle).value, isFalse);
      expect(local.online, isTrue);
      expect(helper.commands.last, {'op': 'allow', 'value': false});
      helper.acknowledge = false;
      await tester.tap(toggle);
      await tester.pump(const Duration(seconds: 6));
      await tester.pumpAndSettle();
      expect(find.textContaining('未响应'), findsOneWidget);
      expect(helper.commands.last['op'], 'stop');
      await tester.tap(find.text('重试'));
      await tester.pumpAndSettle();
      expect(helpers.length, 2);
      expect(local.allowed, isFalse);
      devices.remove(linux);
      await tester.tap(find.byTooltip('刷新设备'));
      await tester.pumpAndSettle();
      expect(find.text('暂无可访问的其他设备'), findsOneWidget);
      expect(find.textContaining('本机已单独列出'), findsOneWidget);
      await tester.pumpWidget(const SizedBox());
      expect(helpers.last.commands.last['op'], 'stop');
    },
  );

  // What the helper is told when it starts: the server, and the CA chosen for
  // that server and no other.
  void signIn() => install(
    (r) async => switch (r.url.path) {
      '/api/auth/login' => reply(tokens),
      '/api/client/register-device' => reply({..._receipt, 'state': 'active'}),
      _ => fail(r.url.path),
    },
  );
  List<Json> starts() => [
    for (final helper in helpers)
      for (final command in helper.commands)
        if (command['op'] == 'start') command,
  ];

  testWidgets('the helper is started with the CA chosen for its server', (
    tester,
  ) async {
    const pem =
        '-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n';
    final trust = ServerTrust(ServerTrust.standardProfile);
    // Chosen for another server: this one's helper learns nothing about it.
    await trust.set(
      'https://other.example:8443',
      ServerCa('other.pem', utf8.encode('BBBB')),
    );
    signIn();
    await login(tester);
    await tester.pumpAndSettle();
    expect(starts(), hasLength(1));
    expect(starts().single['server'], origin);
    expect(starts().single, isNot(contains('ca')));
    final without = Map.of(starts().single);

    local.stop();
    await trust.set(origin, ServerCa('ca.pem', utf8.encode(pem)));
    signIn();
    await login(tester);
    await tester.pumpAndSettle();
    expect(starts(), hasLength(1));
    expect(starts().single['server'], origin);
    expect(starts().single['ca'], pem);
    // The CA is all that differs; the rest of the message is as before.
    expect({...starts().single}..remove('ca'), without);
    local.stop();
    await tester.pumpWidget(const SizedBox());
  });

  group('system service mode', () {
    Future<void> open(
      WidgetTester tester,
      Future<ProcessResult> Function(String) invoke,
    ) async {
      install(
        (r) async =>
            r.url.path == '/api/auth/login' ? reply(tokens) : fail(r.url.path),
        service: () async => true,
        serviceMode: invoke,
      );
      await login(tester);
      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: ListenableBuilder(
              listenable: local,
              builder: (_, _) => LocalDeviceCard(device: local, onRetry: () {}),
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(helpers, isEmpty);
      expect(local.served, isTrue);
    }

    Future<void> tap(WidgetTester tester, String label) async {
      final target = find.text(label);
      await tester.ensureVisible(target);
      await tester.tap(target);
      await tester.pumpAndSettle();
    }

    ProcessResult ok(String value) =>
        ProcessResult(1, 0, 'mode=$value\r\n', '');

    testWidgets(
      'local mode selects unattended, reads back and revokes without handoff settings',
      (tester) async {
        var mode = 'assistance';
        final calls = <String>[];
        await open(tester, (action) async {
          calls.add(action);
          if (action == 'enable') mode = 'unattended';
          if (action == 'disable') mode = 'assistance';
          return ok(mode);
        });
        await tap(tester, '模式 · 远程协助');
        expect(find.text('禁止远控'), findsNothing);
        await tap(tester, '无人值守');
        expect(find.textContaining('安全桌面权限'), findsOneWidget);
        expect(find.textContaining('不适用于 RDP'), findsOneWidget);
        expect(find.byType(TextField), findsNothing);
        await tap(tester, '确认开启无人值守');
        expect(local.unattended, isTrue);
        await tap(tester, '模式 · 无人值守');
        await tap(tester, '远程协助');
        await tap(tester, '保存');
        expect(local.unattended, isFalse);
        expect(calls, ['status', 'enable', 'status', 'disable', 'status']);
        expect(helpers, isEmpty);
      },
    );

    testWidgets(
      'limited approval stays limited until explicitly changed, other users are read-only',
      (tester) async {
        var mode = 'limited';
        final calls = <String>[];
        await open(tester, (action) async {
          calls.add(action);
          if (action == 'disable') mode = 'assistance';
          return ok(mode);
        });
        expect(local.unattended, isFalse);
        await tap(tester, '模式 · 无人值守（限原账号接续）');
        expect(find.textContaining('开启无人值守将替换原范围'), findsOneWidget);
        expect(
          tester
              .widget<FilledButton>(find.widgetWithText(FilledButton, '保存'))
              .onPressed,
          isNull,
        );
        await tap(tester, '远程协助');
        await tap(tester, '保存');
        mode = 'other';
        await local.refresh();
        await tester.pumpAndSettle();
        expect(local.canToggle, isFalse);
        await local.setServiceUnattended(true);
        expect(calls, ['status', 'disable', 'status', 'status']);
      },
    );

    testWidgets(
      'unverified or rejected service state never claims unattended',
      (tester) async {
        var status = 'unattended\nmode=assistance';
        await open(
          tester,
          (action) async =>
              action == 'status' ? ok(status) : ProcessResult(1, 1, '', ''),
        );
        expect(local.canToggle, isFalse);
        expect(local.serviceMode, isNull);
        expect(find.textContaining('无法读取远控模式'), findsOneWidget);
        status = 'assistance';
        await tester.tap(find.byTooltip('刷新远控模式'));
        await tester.pumpAndSettle();
        await local.setServiceUnattended(true);
        await tester.pumpAndSettle();
        expect(local.unattended, isFalse);
        expect(find.textContaining('未能更改远控模式'), findsOneWidget);
      },
    );

    testWidgets('late service response is discarded after sign out', (
      tester,
    ) async {
      final pending = Completer<ProcessResult>();
      final calls = <String>[];
      await open(tester, (action) async {
        calls.add(action);
        return action == 'status' ? ok('assistance') : await pending.future;
      });
      final save = local.setServiceUnattended(true);
      expect(local.changing, isTrue);
      local.stop();
      pending.complete(ok('unattended'));
      await save;
      expect(local.unattended, isFalse);
      expect(local.serviceMode, isNull);
      expect(calls, ['status', 'enable']);
    });
  });

  testWidgets('a machine whose system service is enrolled is served by it', (
    tester,
  ) async {
    var enrolled = true;
    final registered = <String>[];
    install((r) async {
      switch (r.url.path) {
        case '/api/auth/login':
          return reply(tokens);
        case '/api/client/register-device':
          registered.add(r.url.path);
          return reply({..._receipt, 'state': 'active'});
        default:
          return fail(r.url.path);
      }
    }, service: () async => enrolled);
    await login(tester);
    await tester.pumpAndSettle();
    // No helper, and no device of the client's own on the server: the service
    // is this machine's one device.
    expect(helpers, isEmpty);
    expect(registered, isEmpty);
    expect(local.served, isTrue);
    expect(local.registering, isFalse);
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: ListenableBuilder(
            listenable: local,
            builder: (_, _) => LocalDeviceCard(device: local, onRetry: () {}),
          ),
        ),
      ),
    );
    expect(find.text('由系统服务提供'), findsOneWidget);
    expect(find.text('允许远程控制'), findsNothing);

    // The service is removed: the client registers again.
    enrolled = false;
    await local.refresh();
    await tester.pumpAndSettle();
    expect(local.served, isFalse);
    expect(registered, hasLength(1));
    expect(helpers, hasLength(1));

    // It steps aside the moment the service is enrolled again.
    enrolled = true;
    final helper = helpers.single;
    await local.refresh();
    await tester.pumpAndSettle();
    expect(local.served, isTrue);
    expect(helper.commands.last['op'], 'stop');
    expect(helpers, hasLength(1));
    // Nothing changed: a running device is left alone.
    enrolled = true;
    await local.refresh();
    await tester.pumpAndSettle();
    expect(local.served, isTrue);
    local.stop();
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets('a service that says nothing leaves the client as it was', (
    tester,
  ) async {
    install(
      (r) async => switch (r.url.path) {
        '/api/auth/login' => reply(tokens),
        '/api/client/register-device' => reply(_receipt),
        _ => fail(r.url.path),
      },
      service: () async => null,
    );
    await login(tester);
    await tester.pumpAndSettle();
    expect(helpers, hasLength(1));
    expect(local.served, isFalse);
    expect(local.state, 'pending');
    local.stop();
    await tester.pumpWidget(const SizedBox());
  });
}

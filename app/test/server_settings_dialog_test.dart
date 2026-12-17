import 'dart:convert';

import 'package:desk_app/desk_session.dart';
import 'package:desk_app/server_settings_dialog.dart';
import 'package:desk_app/server_trust.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import 'fixtures.dart';

const origin = 'https://desk.example:8443';
const other = 'https://other.example';
final pem = Uint8List.fromList(
  utf8.encode('-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n'),
);
final otherPem = Uint8List.fromList(
  utf8.encode('-----BEGIN CERTIFICATE-----\nBBBB\n-----END CERTIFICATE-----\n'),
);
final cert = CaInfo(
  '${'AA:' * 31}AA',
  'CN=Desk Test CA',
  'CN=Desk Root',
  DateTime.utc(2036, 1, 1).millisecondsSinceEpoch,
);

/// What reached the probe or the service section, field by field: the bytes
/// come back from storage as another object, so records are not comparable.
void expectCa((String?, List<int>?) seen, (String?, List<int>?) wanted) {
  expect(seen.$1, wanted.$1);
  expect(seen.$2, wanted.$2);
}

void main() {
  setUp(freshStorage);
  ServerTrust trust() => ServerTrust(ServerTrust.standardProfile);

  // Two fields in the dialog: the address is the one with the example hint.
  final address = find.byWidgetPredicate(
    (widget) =>
        widget is TextField &&
        widget.decoration?.hintText == 'https://desk.example.com:8443',
  );
  final pathField = find.widgetWithText(TextField, '证书文件路径');

  /// Opens the dialog over an empty page, starting from [server]. Returns
  /// what the dialog hands back once it closes.
  Future<List<String?>> open(
    WidgetTester tester, {
    String server = origin,
    Future<ServerCa?> Function()? pick,
    Future<ServerCa?> Function(String path)? readPath,
    List<CaInfo> Function(Uint8List pem)? describe,
    Future<Probe> Function(String origin, Uint8List? ca)? probe,
    Widget Function(String? server, Uint8List? ca)? service,
  }) async {
    final account = session((r) async => fail('no request expected'));
    addTearDown(account.dispose);
    // The dialog is taller than the default test window; show all of it.
    tester.view.physicalSize = const Size(1280, 1800);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    final closed = <String?>[];
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: Builder(
            builder: (context) => TextButton(
              onPressed: () async => closed.add(
                await showDialog<String>(
                  context: context,
                  builder: (_) => ServerSettingsDialog(
                    account: account,
                    server: server,
                    pick: pick ?? () async => null,
                    readPath: readPath ?? ServerTrust.fromPath,
                    describe: describe ?? (_) => const [],
                    probe: probe ?? (_, _) async => Probe.unreachable,
                    service: service,
                  ),
                ),
              ),
              child: const Text('open'),
            ),
          ),
        ),
      ),
    );
    await tester.tap(find.text('open'));
    await tester.pumpAndSettle();
    return closed;
  }

  Future<void> close(WidgetTester tester) async {
    await tester.tap(find.text('保存并关闭'));
    await tester.pumpAndSettle();
  }

  bool selected(WidgetTester tester, String label) => tester
      .widget<ChoiceChip>(find.widgetWithText(ChoiceChip, label))
      .selected;

  testWidgets(
    'a chosen CA is kept for that server alone and shown to compare',
    (tester) async {
      var asked = 0;
      await open(
        tester,
        pick: () async {
          asked++;
          return ServerCa('ca.pem', pem);
        },
        describe: (_) => [cert],
      );
      expect(selected(tester, '使用系统信任'), isTrue);
      // Nothing is asked before the user chooses to.
      expect(asked, 0);

      await tester.tap(find.text('自定义 CA 证书'));
      await tester.pumpAndSettle();
      expect(asked, 1);
      expect(selected(tester, '自定义 CA 证书'), isTrue);
      expect(find.text('ca.pem'), findsOneWidget);
      expect(find.text('主体  CN=Desk Test CA'), findsOneWidget);
      expect(find.text('签发者  CN=Desk Root'), findsOneWidget);
      expect(find.text('有效期至  2036-01-01'), findsOneWidget);
      expect(find.text(cert.sha256), findsOneWidget);
      expect(find.textContaining('请与服务器管理员核对指纹'), findsOneWidget);

      final saved = await trust().load();
      expect(saved.keys, [origin]);
      expect(saved[origin]!.pem, pem);
      expect(saved[origin]!.name, 'ca.pem');
      expect(await ServerTrust.standardCa(other), isNull);
      await close(tester);
      expect(find.text('连接设置'), findsNothing);
    },
  );

  testWidgets('a file dialog closed without a file changes nothing', (
    tester,
  ) async {
    await open(tester);
    await tester.tap(find.text('自定义 CA 证书'));
    await tester.pumpAndSettle();
    expect(selected(tester, '使用系统信任'), isTrue);
    expect(find.textContaining('无法读取证书文件'), findsNothing);
    expect(await trust().load(), isEmpty);
  });

  testWidgets('the CA follows the address it was chosen for', (tester) async {
    await trust().set(origin, ServerCa('ca.pem', pem));
    await trust().set(other, ServerCa('other.pem', otherPem));
    await open(tester, describe: (_) => [cert]);
    expect(find.text('ca.pem'), findsOneWidget);
    expect(await ServerTrust.standardCa(origin), pem);
    expect(await ServerTrust.standardCa(other), otherPem);

    await tester.enterText(address, other);
    await tester.pumpAndSettle();
    expect(find.text('other.pem'), findsOneWidget);
    expect(find.text('ca.pem'), findsNothing);

    // An address without a chosen CA is back on the system trust.
    await tester.enterText(address, 'https://third.example');
    await tester.pumpAndSettle();
    expect(find.text('other.pem'), findsNothing);
    expect(selected(tester, '使用系统信任'), isTrue);

    // What is not an address at all has no CA to show and offers none.
    await tester.enterText(address, 'desk.example.com');
    await tester.pumpAndSettle();
    expect(
      find.text('请先填写 HTTPS 服务器地址，例如 https://desk.example.com:8443'),
      findsOneWidget,
    );
    expect(selected(tester, '使用系统信任'), isFalse);
    expect(selected(tester, '自定义 CA 证书'), isFalse);
    // Neither server lost anything while the text was being edited.
    expect((await trust().load()).keys, unorderedEquals([origin, other]));
  });

  testWidgets('the address typed here is handed back to the sign-in form', (
    tester,
  ) async {
    final closed = await open(tester, server: '');
    expect(
      find.text('请先填写 HTTPS 服务器地址，例如 https://desk.example.com:8443'),
      findsOneWidget,
    );
    await tester.enterText(address, ' https://desk.example.com:8443 ');
    await tester.pumpAndSettle();
    expect(
      find.text('请先填写 HTTPS 服务器地址，例如 https://desk.example.com:8443'),
      findsNothing,
    );
    expect(selected(tester, '使用系统信任'), isTrue);
    await close(tester);
    // As typed: the sign-in form validates the address in its own field.
    expect(closed, [' https://desk.example.com:8443 ']);
  });

  testWidgets(
    'a file that holds no certificate is refused and nothing gets trusted',
    (tester) async {
      await open(
        tester,
        pick: () async => ServerCa('notes.pem', pem),
        describe: (_) => const [],
      );
      await tester.tap(find.text('自定义 CA 证书'));
      await tester.pumpAndSettle();
      expect(find.text('文件里没有证书，请选择 PEM 或 DER 格式的 CA 证书'), findsOneWidget);
      expect(selected(tester, '使用系统信任'), isTrue);
      expect(find.text('notes.pem'), findsNothing);
      expect(await trust().load(), isEmpty);
    },
  );

  testWidgets("desk-agent's own refusal of a file reaches the user", (
    tester,
  ) async {
    await open(tester, pick: () async => throw const DeskError('证书文件是空的'));
    await tester.tap(find.text('自定义 CA 证书'));
    await tester.pumpAndSettle();
    expect(find.text('证书文件是空的'), findsOneWidget);
    expect(await trust().load(), isEmpty);
  });

  testWidgets('测试连接 reports what the probe found, with the chosen CA', (
    tester,
  ) async {
    await trust().set(origin, ServerCa('ca.pem', pem));
    final asked = <(String, List<int>?)>[];
    var answer = Probe.untrusted;
    await open(
      tester,
      describe: (_) => [cert],
      probe: (origin, ca) async {
        asked.add((origin, ca == null ? null : List<int>.of(ca)));
        return answer;
      },
    );
    Future<void> probe() async {
      await tester.tap(find.text('测试连接'));
      await tester.pumpAndSettle();
    }

    await probe();
    expect(asked, hasLength(1));
    expectCa(asked.single, (origin, pem));
    expect(find.text('无法连接：证书仍不受信任，请检查所选 CA 证书是否与这台服务器匹配。'), findsOneWidget);

    answer = Probe.unreachable;
    await probe();
    expect(find.text('无法连接服务器，请检查地址、端口和网络。'), findsOneWidget);

    answer = Probe.trusted;
    await probe();
    expect(find.text('连接成功，服务器证书受信任。'), findsOneWidget);
    expect(find.text('无法连接服务器，请检查地址、端口和网络。'), findsNothing);

    // Without a chosen CA the same answer names the way out.
    await tester.tap(find.text('清除'));
    await tester.pumpAndSettle();
    answer = Probe.untrusted;
    await probe();
    expectCa(asked.last, (origin, null));
    expect(find.text('无法连接：服务器证书不受信任。它使用私有 CA 时，请选择该 CA 证书。'), findsOneWidget);
  });

  testWidgets('清除 hands the server back to the system trust', (tester) async {
    final revision = ServerTrust.revision;
    await trust().set(origin, ServerCa('ca.pem', pem));
    final bumped = ServerTrust.revision;
    expect(bumped, greaterThan(revision));
    await open(tester, describe: (_) => [cert]);
    expect(find.text('ca.pem'), findsOneWidget);
    await tester.tap(find.text('清除'));
    await tester.pumpAndSettle();
    expect(find.text('ca.pem'), findsNothing);
    expect(selected(tester, '使用系统信任'), isTrue);
    expect(await ServerTrust.standardCa(origin), isNull);
    expect(ServerTrust.revision, greaterThan(bumped));
  });

  testWidgets('the device service section is given this server and its CA', (
    tester,
  ) async {
    final seen = <(String?, List<int>?)>[];
    await open(
      tester,
      pick: () async => ServerCa('ca.pem', pem),
      describe: (_) => [cert],
      service: (server, ca) {
        seen.add((server, ca == null ? null : List<int>.of(ca)));
        return const Text('the device service');
      },
    );
    expect(find.text('the device service'), findsOneWidget);
    expectCa(seen.last, (origin, null));
    await tester.tap(find.text('自定义 CA 证书'));
    await tester.pumpAndSettle();
    expectCa(seen.last, (origin, pem));
    // A text that is not an address leaves it without one.
    await tester.enterText(address, 'nope');
    await tester.pumpAndSettle();
    expectCa(seen.last, (null, null));
  });

  testWidgets('without the device service the dialog has no such section', (
    tester,
  ) async {
    await open(tester);
    expect(find.text('本机设备服务'), findsNothing);
  });

  testWidgets('the path typed in is read where no file dialog is used', (
    tester,
  ) async {
    final read = <String>[];
    await open(
      tester,
      describe: (_) => [cert],
      readPath: (path) async {
        read.add(path);
        return ServerCa('ca.crt', pem);
      },
    );
    await tester.enterText(pathField, r' C:\cert\ca.crt ');
    await tester.tap(find.byTooltip('读取'));
    await tester.pumpAndSettle();
    // Without the spaces the user left around it.
    expect(read, [r'C:\cert\ca.crt']);
    expect(selected(tester, '自定义 CA 证书'), isTrue);
    expect(find.text('ca.crt'), findsOneWidget);
    expect(find.text(cert.sha256), findsOneWidget);
    final saved = await trust().load();
    expect(saved.keys, [origin]);
    expect(saved[origin]!.pem, pem);
  });

  testWidgets('an empty path asks for one, an unreadable one says so', (
    tester,
  ) async {
    final asked = <String>[];
    await open(
      tester,
      describe: (_) => [cert],
      readPath: (path) async {
        asked.add(path);
        // What the reader answers for a file that is not there; the reader
        // itself is exercised against the disk in server_trust_test.
        throw const DeskError('读不到这个文件，请检查路径');
      },
    );
    await tester.tap(find.byTooltip('读取'));
    await tester.pumpAndSettle();
    expect(find.text('请先填写证书文件的路径'), findsOneWidget);
    expect(asked, isEmpty);

    await tester.enterText(pathField, r'C:\no-such-dir\ca.crt');
    await tester.tap(find.byTooltip('读取'));
    await tester.pumpAndSettle();
    expect(asked, [r'C:\no-such-dir\ca.crt']);
    expect(find.text('读不到这个文件，请检查路径'), findsOneWidget);
    expect(find.text('请先填写证书文件的路径'), findsNothing);
    expect(selected(tester, '使用系统信任'), isTrue);
    expect(await trust().load(), isEmpty);
    // Free again for the next try: Enter in the field reads the path too.
    await tester.enterText(pathField, '   ');
    await tester.testTextInput.receiveAction(TextInputAction.done);
    await tester.pumpAndSettle();
    expect(find.text('请先填写证书文件的路径'), findsOneWidget);
    expect(asked, hasLength(1));
  });

  testWidgets('what went wrong is said, in place of a catch-all', (
    tester,
  ) async {
    // The file dialog's other half missing: what a stacked install leaves.
    await open(
      tester,
      pick: () async => throw MissingPluginException(
        'No implementation found for method openFile on channel '
        'plugins.flutter.io/file_selector',
      ),
    );
    await tester.tap(find.text('自定义 CA 证书'));
    await tester.pumpAndSettle();
    expect(find.textContaining('文件选择组件没有加载，这份客户端不完整，请重新安装'), findsOneWidget);
    // The exact words are kept for a search or a report.
    expect(find.textContaining('method openFile'), findsOneWidget);
    expect(find.text('无法读取证书文件。'), findsNothing);
    expect(await trust().load(), isEmpty);

    // Windows refusing to show the dialog.
    await close(tester);
    await open(
      tester,
      pick: () async => throw PlatformException(
        code: 'System error',
        message: 'Could not show dialog',
        details: -2147467259,
      ),
    );
    await tester.tap(find.text('自定义 CA 证书'));
    await tester.pumpAndSettle();
    expect(
      find.text('无法读取证书文件：Could not show dialog（-2147467259）'),
      findsOneWidget,
    );

    // A controller library that cannot describe the certificate.
    await close(tester);
    await open(
      tester,
      pick: () async => ServerCa('ca.pem', pem),
      describe: (_) => throw StateError('no desk_ca_info'),
    );
    await tester.tap(find.text('自定义 CA 证书'));
    await tester.pumpAndSettle();
    expect(find.text('无法读取证书信息，请重新安装客户端后再试'), findsOneWidget);
    // Not trusted blind: without its description there is nothing to compare.
    expect(await trust().load(), isEmpty);
    expect(selected(tester, '使用系统信任'), isTrue);
  });

  test(
    'the fingerprint shown is short enough for a row and still tells CAs apart',
    () {
      expect(cert.short, hasLength(lessThan(40)));
      expect(cert.short, startsWith('AA:AA:AA:AA'));
      expect(cert.short, endsWith('AA:AA'));
      expect(CaInfo('${'BB:' * 31}BB', '', '', 0).short, isNot(cert.short));
      expect(cert.expires, '2036-01-01');
    },
  );
}

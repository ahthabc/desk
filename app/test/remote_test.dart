import 'dart:async';
import 'dart:ui' show AppExitResponse;

import 'package:desk_app/desk_session.dart';
import 'package:desk_app/remote.dart';
import 'package:desk_app/remote_view.dart';
import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import 'fixtures.dart';

const active = RemoteInfo(
  phase: RemotePhase.active,
  textureId: 3,
  width: 1000,
  height: 500,
  direct: false,
  rttMs: 45,
  fps: 29,
  canControl: true,
);

class FakeRemote extends ValueNotifier<RemoteInfo> implements Remote {
  FakeRemote() : super(active);
  final events = <Object>[];
  bool closed = false;
  Completer<void>? closing;
  int closeCount = 0;
  @override
  Future<void> start(String origin, IssueTicket issue) async {}
  @override
  void move(double x, double y) => events.add(Offset(x, y));
  @override
  void key(int usage, bool down) => events.add(('key', usage, down));
  @override
  void button(int button, bool down) => events.add(('button', button, down));
  @override
  void wheel(double x, double y) => events.add(('wheel', x, y));
  @override
  void requestSas() => events.add('sas');
  @override
  void focusLost() => events.add('release');
  @override
  Future<void> close() async {
    closeCount++;
    await closing?.future;
    closed = true;
  }
}

void main() {
  late FakeRemote remote;
  setUp(() => remote = FakeRemote());
  Future<void> open(WidgetTester tester, {bool view = false}) async {
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(800, 600);
    addTearDown(tester.view.reset);
    await tester.pumpWidget(
      MaterialApp(
        home: RemoteView(
          device: Device.fromJson({...mac, if (view) 'permission': 'view'}),
          origin: origin,
          remote: remote,
          issue: (_, _) async => ticket,
          onExit: () {},
        ),
      ),
    );
    await tester.pumpAndSettle();
  }

  Future<void> input(WidgetTester tester) async {
    await tester.tapAt(const Offset(400, 300), kind: PointerDeviceKind.mouse);
    await tester.pump();
    await tester.sendKeyEvent(LogicalKeyboardKey.keyA);
    await tester.sendEventToBinding(
      const PointerScrollEvent(
        position: Offset(400, 300),
        scrollDelta: Offset(0, 20),
      ),
    );
  }

  testWidgets('only an advertised Windows console offers a security request', (
    tester,
  ) async {
    final pc = Device.fromJson({
      ...mac,
      'os': 'windows',
      'windowsDesktops': [
        {
          'id': 'a' * 32,
          'sessionNumber': 1,
          'transport': 'console',
          'locked': false,
          'canRequestSas': true,
        },
      ],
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
    await tester.tap(find.byTooltip('发送 Ctrl+Alt+Delete'));
    expect(remote.events, contains('sas'));
    expect(remote.events.whereType<(String, int, bool)>(), isEmpty);
    remote.value = const RemoteInfo(phase: RemotePhase.paused);
    await tester.pump();
    expect(find.byTooltip('发送 Ctrl+Alt+Delete'), findsNothing);
  });
  testWidgets('missing desktop does not assume the user logged out', (
    tester,
  ) async {
    await open(tester);
    remote.value = const RemoteInfo(
      phase: RemotePhase.ended,
      reason: 'NO_ACTIVE_SESSION',
    );
    await tester.pump();
    expect(find.textContaining('本地桌面'), findsOneWidget);
    expect(find.textContaining('没有已登录'), findsNothing);
  });

  testWidgets('view permission overrides native control flag', (tester) async {
    await open(tester, view: true);
    expect(find.byType(Texture), findsOneWidget);
    expect(find.text('仅查看'), findsOneWidget);
    await input(tester);
    expect(remote.events, isEmpty);
  });
  testWidgets('Windows only routes keys while the remote surface is focused', (
    tester,
  ) async {
    final changes = <bool>[];
    const channel = MethodChannel('desk/remote_keyboard');
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(channel, (call) async {
      if (call.method == 'setActive') changes.add(call.arguments as bool);
      return null;
    });
    addTearDown(() => messenger.setMockMethodCallHandler(channel, null));
    await open(tester, view: true);
    await input(tester);
    expect(changes, isEmpty);
    await tester.pumpWidget(const SizedBox());
    remote = FakeRemote();
    await open(tester);
    expect(changes, isEmpty);
    await input(tester);
    expect(changes, [true]);
    await tester.sendKeyEvent(LogicalKeyboardKey.digit7);
    await tester.sendKeyEvent(LogicalKeyboardKey.backspace);
    expect(
      remote.events,
      containsAllInOrder([
        ('key', 0x24, true),
        ('key', 0x24, false),
        ('key', 0x2a, true),
        ('key', 0x2a, false),
      ]),
    );
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    await tester.pump();
    expect(changes, [true, false]);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pump();
    expect(changes.last, isTrue);
    remote.value = const RemoteInfo(phase: RemotePhase.paused);
    await tester.pump();
    expect(changes.last, isFalse);
    remote.value = active;
    await tester.pump();
    await input(tester);
    expect(changes.last, isTrue);
    await tester.pumpWidget(const SizedBox());
    expect(changes.last, isFalse);
  }, variant: TargetPlatformVariant.only(TargetPlatform.windows));

  testWidgets('only controllable Mac video hides the duplicate local pointer', (
    tester,
  ) async {
    final hidden = find.byWidgetPredicate(
      (w) => w is MouseRegion && w.cursor == SystemMouseCursors.none,
    );
    await open(tester, view: true);
    expect(hidden, findsNothing);
    await open(tester);
    expect(
      find.ancestor(of: find.byType(Texture), matching: hidden),
      findsOneWidget,
    );
    expect(find.ancestor(of: find.text('断开'), matching: hidden), findsNothing);
    remote.value = const RemoteInfo(phase: RemotePhase.paused);
    await tester.pump();
    expect(hidden, findsNothing);
  });
  testWidgets(
    'secure desktop hides old texture and blocks input until active',
    (tester) async {
      await open(tester);
      await input(tester);
      expect(
        remote.events,
        containsAllInOrder([
          ('button', 1, true),
          ('button', 1, false),
          ('key', 4, true),
          ('key', 4, false),
          ('wheel', 0.0, -1.0),
        ]),
      );
      remote.value = const RemoteInfo(
        phase: RemotePhase.paused,
        canControl: true,
        textureId: 3,
        width: 1000,
        height: 500,
        reason: 'DESKTOP_UNAVAILABLE',
      );
      await tester.pump();
      expect(remote.events.last, 'release');
      expect(find.byType(Texture), findsNothing);
      expect(find.textContaining('锁屏'), findsOneWidget);
      expect(find.textContaining('显示器'), findsOneWidget);
      remote.events.clear();
      await input(tester);
      expect(remote.events, isEmpty);
      remote.value = active;
      await tester.pump();
      await input(tester);
      expect(remote.events, contains(('key', 4, true)));
    },
  );
  testWidgets(
    'loss of application focus releases held input and hides keys while inactive',
    (tester) async {
      await open(tester);
      await tester.tap(find.byType(Texture), kind: PointerDeviceKind.mouse);
      await tester.pump();
      await tester.sendKeyDownEvent(LogicalKeyboardKey.shiftLeft);
      expect(remote.events.last, ('key', 225, true));
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
      await tester.pump();
      expect(remote.events.last, 'release');
      remote.events.clear();
      await tester.sendKeyUpEvent(LogicalKeyboardKey.shiftLeft);
      expect(remote.events, isEmpty);
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    },
  );
  testWidgets(
    'fit preserves aspect, converts clicks and exposes raw dimensions and live stats',
    (tester) async {
      await open(tester);
      expect(find.textContaining('中继'), findsOneWidget);
      expect(find.textContaining('45 ms'), findsOneWidget);
      expect(find.textContaining('29 FPS'), findsOneWidget);
      final bounds = tester.getRect(find.byType(Texture));
      expect(bounds.width / bounds.height, 2);
      await tester.tapAt(bounds.center, kind: PointerDeviceKind.mouse);
      expect(remote.events, contains(const Offset(.5, .5)));
      await tester.tap(find.byTooltip('原始大小'));
      await tester.pumpAndSettle();
      expect(tester.getSize(find.byType(Texture)), const Size(1000, 500));
      await tester.tap(find.byTooltip('适应窗口'));
      await tester.pumpAndSettle();
      expect(tester.getRect(find.byType(Texture)), bounds);
      await tester.tap(find.text('断开'));
      await tester.pumpAndSettle();
      expect(remote.closed, isTrue);
    },
  );
  testWidgets('revocation removes the frame and shows a specific explanation', (
    tester,
  ) async {
    await open(tester);
    remote.value = const RemoteInfo(
      phase: RemotePhase.ended,
      reason: 'REVOKED',
    );
    await tester.pump();
    expect(find.textContaining('管理员'), findsOneWidget);
    expect(find.byType(Texture), findsNothing);
    expect(remote.closed, isTrue);
  });

  testWidgets('drag and key repeat cannot resume across a desktop pause', (
    tester,
  ) async {
    await open(tester);
    final drag = await tester.startGesture(
      const Offset(300, 300),
      kind: PointerDeviceKind.mouse,
    );
    await tester.pump();
    await tester.sendKeyDownEvent(LogicalKeyboardKey.keyX);
    remote.value = const RemoteInfo(phase: RemotePhase.paused);
    await tester.pump();
    remote.value = active;
    await tester.pump();
    remote.events.clear();
    await drag.moveBy(const Offset(2, 1));
    await drag.up();
    await tester.sendKeyRepeatEvent(LogicalKeyboardKey.keyX);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.keyX);
    expect(remote.events, isEmpty);
  });

  testWidgets('original size maps each texture pixel to one display pixel', (
    tester,
  ) async {
    await open(tester);
    tester.view.devicePixelRatio = 2;
    tester.view.physicalSize = const Size(1600, 1200);
    await tester.pumpAndSettle();
    await tester.tap(find.byTooltip('原始大小'));
    await tester.pumpAndSettle();
    expect(tester.getSize(find.byType(Texture)), const Size(500, 250));
  });

  testWidgets(
    'large original frames can pan locally without sending a remote click',
    (tester) async {
      await open(tester);
      remote.value = const RemoteInfo(
        phase: RemotePhase.active,
        textureId: 3,
        width: 1920,
        height: 1080,
        canControl: true,
      );
      await tester.pump();
      await tester.tap(find.byTooltip('原始大小'));
      await tester.pumpAndSettle();
      final initial = tester.getTopLeft(find.byType(Texture));
      await tester.dragFrom(
        const Offset(796, 180),
        const Offset(0, 90),
        kind: PointerDeviceKind.mouse,
      );
      await tester.pumpAndSettle();
      expect(tester.getTopLeft(find.byType(Texture)).dy, lessThan(initial.dy));
      expect(remote.events, isNot(contains(('button', 1, true))));
    },
  );

  testWidgets(
    'a generation jump clears held inputs even when polling skipped pause',
    (tester) async {
      await open(tester);
      final drag = await tester.startGesture(
        const Offset(300, 300),
        kind: PointerDeviceKind.mouse,
      );
      await tester.pump();
      await tester.sendKeyDownEvent(LogicalKeyboardKey.keyX);
      remote.value = const RemoteInfo(
        generation: 3,
        phase: RemotePhase.active,
        textureId: 3,
        width: 1000,
        height: 500,
        direct: false,
        rttMs: 45,
        fps: 29,
        canControl: true,
      );
      await tester.pump();
      remote.events.clear();
      await drag.moveBy(const Offset(2, 1));
      await drag.up();
      await tester.sendKeyRepeatEvent(LogicalKeyboardKey.keyX);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.keyX);
      expect(remote.events, isEmpty);
      await input(tester);
      expect(remote.events, contains(('key', 4, true)));
    },
  );

  testWidgets('desktop exit releases input and waits for one remote close', (
    tester,
  ) async {
    remote.closing = Completer<void>();
    await open(tester);
    await tester.tap(find.byType(Texture), kind: PointerDeviceKind.mouse);
    await tester.pump();
    AppExitResponse? decision;
    final request = tester.binding.handleRequestAppExit().then(
      (response) => decision = response,
    );
    await tester.pump();
    expect(decision, isNull);
    expect(remote.events.last, 'release');
    expect(remote.closeCount, 1);
    remote.events.clear();
    await input(tester);
    expect(remote.events, isEmpty);
    remote.closing!.complete();
    await tester.pump();
    expect(await request, AppExitResponse.exit);
    await tester.pumpWidget(const SizedBox());
    expect(remote.closeCount, 1);
  });
}

import 'package:flutter/foundation.dart';

enum RemotePhase { connecting, waiting, active, paused, reconnecting, ended }

@immutable
class RemoteInfo {
  const RemoteInfo({
    this.phase = RemotePhase.connecting,
    this.textureId = -1,
    this.generation = 0,
    this.width = 0,
    this.height = 0,
    this.direct = true,
    this.rttMs = 0,
    this.fps = 0,
    this.reason = '',
    this.canControl = false,
    this.secure = false,
  });

  final RemotePhase phase;
  final int textureId, width, height, rttMs, fps;
  final int generation;
  final bool direct, canControl;

  /// The current desktop epoch is a Windows secure desktop (logon, lock or
  /// UAC) or the macOS lock screen.
  final bool secure;
  final String reason;
}

/// The issuer returns the API response data with a current accessToken.
/// reconnectOf is empty for the initial request.
typedef IssueTicket = Future<Map<String, dynamic>> Function(
  String publicKey,
  String reconnectOf,
);

abstract interface class Remote implements ValueListenable<RemoteInfo> {
  Future<void> start(String origin, IssueTicket issue);
  void move(double x, double y);
  void button(int button, bool down);
  void wheel(double dx, double dy);
  void key(int usage, bool down);
  void requestSas();
  void focusLost();
  Future<void> close();
}

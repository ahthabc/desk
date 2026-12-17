part of 'desk_session.dart';

/// A change of Windows console invalidates the old desktop ticket. Keep only
/// the identity to verify against the next grant, never the grant itself.
class WindowsHandoff {
  WindowsHandoff._(this._account, this._deviceId, this._screen)
    : _generation = _account._generation;

  final DeskSession _account;
  final int _generation;
  final String _deviceId;
  final WindowsDesktop _screen;
  String? _deviceKey, _sessionId;
  WindowsDesktop? _replacement;
  bool _attempted = false;

  static bool _eligible(Device device) =>
      device.os == 'Windows' &&
      device.online &&
      device.control &&
      !device.desktopClient &&
      device.windowsSecureDesktop == 'granted';

  /// Why a sign-in on this screen will not be followed, as a fixed label for
  /// the diagnostics. Null when it will be.
  static String? refusal(Device device, WindowsDesktop? screen) {
    if (screen == null) return 'no_desktop';
    if (!screen.logonScreen) return 'not_logon_screen';
    if (!screen.canRequestSas) return 'no_sas';
    if (!_eligible(device)) return 'not_eligible';
    if (device.desktops.singleOrNull != screen) {
      return 'desktops=${device.desktops.length}';
    }
    return null;
  }

  static WindowsHandoff? forScreen(
    DeskSession account,
    Device device,
    WindowsDesktop? screen,
  ) => refusal(device, screen) == null
      ? WindowsHandoff._(account, device.id, screen!)
      : null;

  bool get _current =>
      !_account._disposed &&
      _account.signedIn &&
      _account._generation == _generation &&
      _account.localDevice?.id != _deviceId &&
      _account.localDevice?.registering != true;

  Future<Json> issue(
    Device device,
    WindowsDesktop desktop,
    String key,
    String reconnectOf,
  ) async {
    const denied = {'error': 'NOT_AUTHORIZED'};
    final initial = desktop == _screen;
    if (!_current ||
        device.id != _deviceId ||
        (initial ? _attempted : desktop != _replacement)) {
      return denied;
    }
    final grant = await _account.issue(
      device,
      key,
      reconnectOf,
      desktop: desktop,
    );
    if (!_current || (initial && _attempted)) return denied;
    if (grant.containsKey('error')) return grant;
    final identity = grant['devicePublicKey'], sid = grant['sessionId'];
    if (identity is! String ||
        !RegExp(r'^[0-9a-f]{64}$').hasMatch(identity) ||
        sid is! String ||
        !RegExp(r'^[0-9a-f]{32}$').hasMatch(sid)) {
      return const {'error': 'TICKET_INVALID'};
    }
    if (initial) {
      _deviceKey ??= identity;
      _sessionId = sid;
    }
    if (_deviceKey != identity || (!initial && sid == _sessionId)) {
      return denied;
    }
    return grant;
  }

  /// Only the server's fresh inventory may name a new target. Never follow
  /// an RDP session, guess among desktops or move a ticket between them.
  Future<(Device, WindowsDesktop)?> lookup(bool Function() active) async {
    // Every way out leaves one line: nothing else tells them apart afterwards.
    (Device, WindowsDesktop)? stop(String reason) {
      Diagnostics.note('handoff stage=lookup_failed reason=$reason');
      return null;
    }

    if (_attempted) return stop('repeated');
    if (_deviceKey == null) return stop('no_grant');
    _attempted = true;
    WindowsDesktop? candidate;
    final deadline = _account._now().add(const Duration(seconds: 12));
    for (var attempt = 0; attempt < 12; attempt++) {
      if (attempt != 0) await Future<void>.delayed(const Duration(seconds: 1));
      if (!active() || !_current) return stop('cancelled');
      final remaining = deadline.difference(_account._now());
      if (remaining <= Duration.zero) return stop('deadline');
      final devices = await _account.devices().timeout(
        remaining,
        onTimeout: () => [],
      );
      if (!active() || !_current) return stop('cancelled');
      final device = devices.where((d) => d.id == _deviceId).singleOrNull;
      if (device == null) return stop('device_missing');
      if (!_eligible(device)) return stop('not_eligible');
      if (device.desktops.length > 1) {
        return stop('desktops=${device.desktops.length}');
      }
      final target = device.desktops.singleOrNull;
      if (target == null || target.id == _screen.id) {
        if (candidate != null) return stop('target_gone');
        continue;
      }
      // canRequestSas is only true on console desktops. It is not authorization.
      if (!target.canRequestSas ||
          target.logonScreen ||
          target.number == _screen.number ||
          (candidate != null &&
              (target.id != candidate.id ||
                  target.number != candidate.number))) {
        return stop('target_rejected');
      }
      candidate = target;
      if (target.locked || device.windowsLogonScreen) continue;
      _replacement = target;
      Diagnostics.note('handoff stage=target polls=${attempt + 1}');
      return (device, target);
    }
    return stop(candidate == null ? 'no_new_desktop' : 'still_locked');
  }
}

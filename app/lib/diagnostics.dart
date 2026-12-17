import 'dart:async';
import 'dart:io';

/// What the app decided, for a bug report. The native session's video log says
/// what happened on the wire; this says why the app did or did not act on it.
/// Fixed labels and counts only: never a name, an address, a key, a ticket or
/// anything that was typed.
abstract final class Diagnostics {
  /// Replaced in tests.
  static void Function(String line)? sink;

  static const _limit = 256 * 1024;
  static Future<void> _queue = Future.value();

  static void note(String line) {
    final custom = sink;
    if (custom != null) return custom(line);
    if (Platform.environment.containsKey('FLUTTER_TEST')) return;
    if (!Platform.isWindows) {
      // The same place as the native video log on these systems.
      try {
        stderr.writeln(line);
      } on Object {
        // Nowhere else to report it.
      }
      return;
    }
    // A Windows GUI build has no stderr. The native video log is next to it.
    final root = Platform.environment['LOCALAPPDATA'];
    if (root == null || root.isEmpty) return;
    final stamped = 'unix_ms=${DateTime.now().millisecondsSinceEpoch} $line\n';
    _queue = _queue.then((_) async {
      try {
        final dir = Directory('$root\\Desk\\logs');
        await dir.create(recursive: true);
        final file = File('${dir.path}\\app.log');
        if (await file.exists() && await file.length() > _limit) {
          await file.rename('${dir.path}\\app.1.log');
        }
        await file.writeAsString(stamped, mode: FileMode.append, flush: true);
      } on Object {
        // A log that cannot be written must not disturb the session.
      }
    });
  }
}

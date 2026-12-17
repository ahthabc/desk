import 'dart:async';
import 'dart:convert';
import 'dart:ffi';
import 'dart:io';
import 'dart:math' as math;
import 'dart:typed_data';

import 'package:ffi/ffi.dart';
import 'package:file_selector/file_selector.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart'
    show MissingPluginException, PlatformException;
import 'package:flutter_secure_storage/flutter_secure_storage.dart';

import 'desk_session.dart' show DeskError;
import 'native_session.dart';

/// What the settings show before a CA is trusted: enough to compare it with
/// what the server's administrator published.
class CaInfo {
  const CaInfo(this.sha256, this.subject, this.issuer, this.notAfterMs);
  factory CaInfo.fromMap(Map<Object?, Object?> json) => CaInfo(
    json['sha256'] as String,
    json['subject'] as String,
    json['issuer'] as String,
    json['notAfterMs'] as int,
  );

  final String sha256, subject, issuer;

  /// Unix milliseconds.
  final int notAfterMs;

  /// The first and last groups stand for the whole on a narrow row.
  String get short => sha256.length > 36
      ? '${sha256.substring(0, 23)}…${sha256.substring(sha256.length - 11)}'
      : sha256;
  String get expires =>
      DateTime.fromMillisecondsSinceEpoch(notAfterMs)
          .toUtc()
          .toIso8601String()
          .substring(0, 10);
}

/// One CA file as the user picked it, always ending up as PEM.
class ServerCa {
  const ServerCa(this.name, this.pem);

  /// Reads a PEM or DER certificate file. DER is the usual form of `.cer`.
  factory ServerCa.fromFile(String name, List<int> bytes) {
    var data = List<int>.of(bytes);
    // A UTF-8 byte order mark, as Notepad writes it.
    if (data.length >= 3 &&
        data[0] == 0xEF &&
        data[1] == 0xBB &&
        data[2] == 0xBF) {
      data = data.sublist(3);
    }
    if (data.isEmpty) throw const DeskError('证书文件是空的');
    String? text;
    try {
      text = utf8.decode(data);
    } on FormatException {
      text = null;
    }
    if (text != null) {
      if (!text.contains('-----BEGIN CERTIFICATE-----')) {
        throw const DeskError('文件里没有证书，请选择 PEM 或 DER 格式的 CA 证书');
      }
      data = utf8.encode(text.replaceAll('\r\n', '\n'));
    } else {
      final body = base64Encode(data);
      data = utf8.encode(
        '-----BEGIN CERTIFICATE-----\n'
        '${[for (var i = 0; i < body.length; i += 64) body.substring(i, math.min(i + 64, body.length))].join('\n')}\n'
        '-----END CERTIFICATE-----\n',
      );
    }
    if (data.length > ServerTrust.limit) {
      throw const DeskError('证书文件过大，请选择一个 CA 证书文件（不超过 8 KB）');
    }
    return ServerCa(name, Uint8List.fromList(data));
  }

  final String name;
  final Uint8List pem;
}

/// The private CA certificates the user chose for servers, one per server.
///
/// Desk always verifies the server's certificate. A server whose CA is not in
/// the system's trust store needs its CA here before the app can sign in to it,
/// the same way `desk-agent enroll --ca` serves the system service.
class ServerTrust {
  ServerTrust(this.profile);

  /// The app's own sign-in profile; test builds keep theirs apart.
  static const standardProfile = 'desk.desktop.account.v1';
  static const limit = 8192, servers = 8;

  /// Changes on every write, so that a session can drop its cached copy.
  static int revision = 0;

  // The trust store works with ad-hoc macOS builds without a Team ID.
  static const _storage = FlutterSecureStorage(
    mOptions: MacOsOptions(
      accountName: 'Desk',
      usesDataProtectionKeychain: false,
    ),
  );
  final String profile;

  /// Server origin → the CA certificates trusted for it.
  Future<Map<String, ServerCa>> load() async {
    final text = await _storage.read(key: '$profile.trust');
    if (text == null) return {};
    Object? saved;
    try {
      saved = jsonDecode(text);
    } on FormatException {
      return {};
    }
    if (saved is! Map) return {};
    final out = <String, ServerCa>{};
    for (final MapEntry(key: String origin, value: Object? entry)
        in saved.entries) {
      if (entry is! Map || entry['ca'] is! String) continue;
      try {
        final ca = ServerCa(
          entry['name'] as String? ?? '',
          base64Decode(entry['ca'] as String),
        );
        if (origin.length <= 2048 && ca.pem.isNotEmpty) out[origin] = ca;
      } on FormatException {
        // An entry that no longer decodes is not a trust decision.
      }
    }
    return out;
  }

  Future<ServerCa?> caFor(String origin) async => (await load())[origin];

  /// The CA chosen for a server under the app's own profile, as PEM.
  static Future<Uint8List?> standardCa(String origin) async =>
      (await ServerTrust(standardProfile).load())[origin]?.pem;

  Future<void> set(String origin, ServerCa ca) async {
    final all = await load();
    all
      ..remove(origin)
      ..[origin] = ca;
    // The oldest server gives way when the list is full.
    while (all.length > servers) {
      all.remove(all.keys.first);
    }
    await _write(all);
  }

  Future<void> remove(String origin) async {
    final all = await load();
    if (all.remove(origin) != null) await _write(all);
  }

  Future<void> _write(Map<String, ServerCa> all) async {
    await _storage.write(
      key: '$profile.trust',
      value: jsonEncode({
        for (final MapEntry(key: String origin, value: ServerCa ca)
            in all.entries)
          origin: {'ca': base64Encode(ca.pem), 'name': ca.name},
      }),
    );
    revision++;
  }

  /// Asks for a certificate file. `dialog` and `read` are replaced in tests.
  static Future<ServerCa?> pick({
    Future<XFile?> Function(List<String> extensions)? dialog,
    Future<List<int>> Function(String path)? read,
  }) async {
    final file = await (dialog ?? _openDialog)(['pem', 'crt', 'cer']);
    if (file == null) return null;
    final bytes = await (read ?? _read)(file.path);
    return ServerCa.fromFile(file.name, bytes);
  }

  /// Reads the certificate from a path the user typed in. For when no file
  /// dialog is wanted, or when none can be shown. Null for an empty path.
  static Future<ServerCa?> fromPath(
    String path, {
    Future<List<int>> Function(String path)? read,
  }) async {
    // Explorer's "Copy as path" puts the path in quotes.
    var text = path.trim();
    if (text.length >= 2 && text.startsWith('"') && text.endsWith('"')) {
      text = text.substring(1, text.length - 1).trim();
    }
    if (text.isEmpty) return null;
    final List<int> bytes;
    try {
      bytes = await (read ?? _read)(text);
    } on FileSystemException {
      throw const DeskError('读不到这个文件，请检查路径');
    }
    final parts = text.split(RegExp(r'[\\/]'));
    return ServerCa.fromFile(parts.last, bytes);
  }

  static Future<List<int>> _read(String path) => File(path).readAsBytes();

  static Future<XFile?> _openDialog(List<String> extensions) => openFile(
    acceptedTypeGroups: [XTypeGroup(label: 'CA 证书', extensions: extensions)],
  );
}

/// Why something outside Desk's own messages failed, in words the user can act
/// on. Shown as it is: the exact text is what a search or a bug report needs.
String failureReason(Object error) {
  if (error is MissingPluginException) {
    // The file dialog and the sign-in records are the plugins on this path.
    final part = '${error.message}'.contains('file_selector')
        ? '文件选择组件'
        : '系统组件';
    return '$part没有加载，这份客户端不完整，请重新安装（$error）';
  }
  if (error is PlatformException) {
    return [
      error.message ?? error.code,
      if (error.details != null) '（${error.details}）',
    ].join();
  }
  if (error is FileSystemException) {
    return '读不到文件：${error.osError?.message ?? error.message}';
  }
  if (error is ArgumentError) return '${error.message}';
  return '$error';
}

/// The system roots and, when given, the CA the user chose for this one server.
/// A new context has no roots of its own, so the system's are asked for.
SecurityContext trustContext(Uint8List? ca) {
  final context = SecurityContext(withTrustedRoots: true);
  if (ca != null) context.setTrustedCertificatesBytes(ca);
  return context;
}

enum Probe { trusted, untrusted, unreachable }

/// Asks the server for its public front page, to learn whether its certificate
/// is trusted and whether it can be reached at all. Sends no credentials.
Future<Probe> probeServer(String origin, Uint8List? ca) async {
  final client = HttpClient(context: trustContext(ca))
    ..connectionTimeout = const Duration(seconds: 10);
  const wait = Duration(seconds: 10);
  try {
    final request = await client.headUrl(Uri.parse('$origin/')).timeout(wait);
    final response = await request.close().timeout(wait);
    await response.drain<void>().timeout(wait);
    return Probe.trusted;
  } on TlsException {
    return Probe.untrusted;
  } on IOException {
    return Probe.unreachable;
  } on TimeoutException {
    return Probe.unreachable;
  } finally {
    client.close(force: true);
  }
}

/// Calls into the controller library, which reads the certificates. Empty when
/// the file holds none.
List<CaInfo> describeCa(Uint8List pem, {DynamicLibrary Function()? load}) {
  final info = (load ?? loadDesk)()
      .lookupFunction<
        Int32 Function(Pointer<Uint8>, Uint32, Pointer<Uint8>, Uint32),
        int Function(Pointer<Uint8>, int, Pointer<Uint8>, int)
      >('desk_ca_info');
  final source = calloc<Uint8>(pem.length);
  final view = source.asTypedList(pem.length);
  view.setAll(0, pem);
  try {
    final needed = info(source, pem.length, nullptr.cast(), 0);
    if (needed <= 0) return const [];
    final buffer = calloc<Uint8>(needed);
    try {
      if (info(source, pem.length, buffer, needed) != needed) {
        return const [];
      }
      final json = jsonDecode(utf8.decode(buffer.asTypedList(needed)));
      final certificates = json is Map ? json['certificates'] : null;
      if (certificates is! List) return const [];
      return [
        for (final entry in certificates)
          if (entry is Map) CaInfo.fromMap(entry),
      ];
    } finally {
      calloc.free(buffer);
    }
  } finally {
    calloc.free(source);
  }
}

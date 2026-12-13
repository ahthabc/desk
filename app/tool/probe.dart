// Only for the isolated smoke test. Reads a disposable grant via stdin.
// This probes the C ABI like a platform texture and never uses a real desktop.
import 'dart:convert';
import 'dart:ffi';
import 'dart:io';

import 'package:ffi/ffi.dart';
import 'package:desk_app/native_session.dart';

void check(bool ok, String error) {
  if (!ok) throw StateError(error);
}

Future<Map<String, dynamic>> issue(
  Map<String, dynamic> cfg,
  String publicKey,
) async {
  final context = SecurityContext()
    ..setTrustedCertificates(Platform.environment['SSL_CERT_FILE']!);
  final http = HttpClient(context: context)..findProxy = (_) => 'DIRECT';
  try {
    final uri = Uri.parse('${cfg["origin"]}/api/client/sessions');
    check(
      uri.scheme == 'https' && uri.host == '127.0.0.1',
      'expected loopback HTTPS',
    );
    final req = await http.postUrl(uri);
    req.followRedirects = false;
    req.headers.contentType = ContentType.json;
    req.headers.set('Authorization', 'Bearer ${cfg["accessToken"]}');
    req.write(
      jsonEncode({
        'controllerPubkey': publicKey,
        'deviceId': cfg['deviceId'],
        'permission': cfg['mode'] == 'view' ? 'view' : 'control',
      }),
    );
    final response = await req.close();
    check(response.statusCode == 200, 'issue failed');
    final data =
        jsonDecode(await response.transform(utf8.decoder).join())['data']
            as Map<String, dynamic>;
    stdout.writeln('SESSION ${data["sessionId"]}');
    return {...data, 'accessToken': cfg['accessToken']};
  } finally {
    http.close(force: true);
  }
}

Future<void> main() async {
  final cfg = jsonDecode(
    await stdin.transform(utf8.decoder).join(),
  ) as Map<String, dynamic>;
  final lib = DynamicLibrary.open(Platform.environment['DESK_TEST_LIB']!);
  final session = NativeSession(lib, cfg['origin']);
  final copy = lib
      .lookupFunction<
        Int32 Function(
          Uint64,
          Pointer<Uint8>,
          Uint32,
          Uint32,
          Pointer<Uint32>,
          Pointer<Uint32>,
        ),
        int Function(
          int,
          Pointer<Uint8>,
          int,
          int,
          Pointer<Uint32>,
          Pointer<Uint32>,
        )
      >('desk_frame_copy');
  const capacity = 320 * 180 * 4;
  final pixels = calloc<Uint8>(capacity);
  final w = calloc<Uint32>(), h = calloc<Uint32>();
  final control = cfg['mode'] != 'view';
  var sent = false;
  final elapsed = Stopwatch()..start();
  try {
    while (true) {
      check(elapsed.elapsed.inSeconds < 33, 'deadline exceeded');
      await Future<void>.delayed(const Duration(milliseconds: 16));
      final state = session.poll();
      check(state['phase'] != 'ended', 'unexpected end ${state["reason"]}');
      if (state['publicKey'] != '') {
        final data = await issue(cfg, state['publicKey']);
        check(session.reply(state['request'], data), 'ticket rejected');
      }
      if (state['phase'] != 'active') continue;
      check(
        state['canControl'] == control &&
            state['direct'] == (cfg['mode'] != 'relay'),
        'wrong policy or path',
      );
      check(
        copy(session.id, pixels, capacity, 1280, w, h) == 1 &&
            w.value == 320 &&
            h.value == 180,
        'texture copy failed',
      );
      if (!sent) {
        check((pixels.value - 24).abs() < 10, 'wrong first frame');
        final generation = state['generation'];
        check(
          session.input(generation, 5, 4) == control,
          'keyboard authorization failed',
        );
        check(session.input(generation, 0) == control, 'focus release failed');
        sent = true;
        if (!control) break;
      } else if ((pixels.value - 204).abs() < 10) {
        break;
      }
    }
  } finally {
    await session.shutdown();
    calloc.free(pixels);
    calloc.free(w);
    calloc.free(h);
  }
  stdout.writeln(cfg['mode'] == 'relay' ? 'PATH relay' : 'PATH direct');
}

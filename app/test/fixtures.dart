import 'dart:convert';

import 'package:desk_app/desk_session.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';

const origin = 'https://desk.example:8443';
const tokens = {'accessToken': 'access-1', 'refreshToken': 'refresh-1'};
const rotated = {'accessToken': 'access-2', 'refreshToken': 'refresh-2'};
const mac = {
  'id': '0123456789abcdef0123456789abcdef',
  'name': 'Studio',
  'os': 'macos',
  'online': true,
  'permission': 'control',
};
const linux = {
  'id': '1123456789abcdef0123456789abcdef',
  'name': 'Server',
  'os': 'linux',
  'online': false,
  'permission': 'view',
};
const ticket = {
  'sessionId': '1234',
  'relayAddr': '',
  'devicePublicKey': 'abcd',
  'ticket': {'signature': 'abcd', 'ticket': '1357'},
};

http.Response reply(Object? data, {int status = 200, String message = ''}) =>
    http.Response.bytes(
      utf8.encode(
        jsonEncode({
          'data': data,
          'code': status == 200 ? 0 : status,
          'message': message,
        }),
      ),
      status,
    );
Map payload(http.Request request) => jsonDecode(request.body) as Map;

DeskSession session(MockClientHandler handle) =>
    DeskSession(client: MockClient(handle));
void freshStorage() => FlutterSecureStorage.setMockInitialValues({});

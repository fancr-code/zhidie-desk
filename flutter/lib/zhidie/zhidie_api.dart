import 'dart:convert';

import 'package:http/http.dart' as http;

import '../models/platform_model.dart';

/// Only a request the bridge has not attempted may use the original transport.
Future<http.Response?> zhidieTryApiRequest(
  Uri url,
  String method, {
  required Map<String, String> headers,
  Object? body,
  required int timeoutSecs,
}) async {
  if (url.scheme != 'https' ||
      url.host != 'rdapi.fancr.top' ||
      url.port != 443 ||
      url.userInfo.isNotEmpty ||
      (body != null && body is! String) ||
      bind.mainGetHardOption(key: 'api-sites').isEmpty) {
    return null;
  }
  final raw = await bind.mainZhidieApiRequest(
    url: url.toString(),
    method: method.toUpperCase(),
    body: body as String?,
    header: jsonEncode(headers),
    timeoutSecs: timeoutSecs,
  );
  if (raw.isEmpty) return null;
  try {
    final response = jsonDecode(raw) as Map<String, dynamic>;
    return http.Response.bytes(
      utf8.encode(response['body'] as String),
      response['status_code'] as int,
      headers: Map<String, String>.from(response['headers'] as Map),
    );
  } catch (_) {
    throw http.ClientException('The HTTP request failed');
  }
}

Future<http.Response> zhidieApiPost(
  Uri url, {
  required Map<String, String> headers,
  required String body,
  required int timeoutSecs,
}) async {
  final response = await zhidieTryApiRequest(url, 'POST',
      headers: headers, body: body, timeoutSecs: timeoutSecs);
  if (response != null) return response;
  return http
      .post(url, headers: headers, body: body)
      .timeout(Duration(seconds: timeoutSecs));
}

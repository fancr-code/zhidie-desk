import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/zhidie/zhidie_connection_diagnostics.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';

class _Binding extends Fake implements RustdeskImpl {
  final options = {'user_info': '{"name":"test-owner"}', 'access_token': 'mock'};
  @override
  bool isIncomingOnly({dynamic hint}) => false;
  @override
  String mainGetLocalOption({required String key, dynamic hint}) => options[key] ?? '';
  @override
  Future<void> mainSetLocalOption({required String key, required String value, dynamic hint}) async {
    options[key] = value;
  }
  @override
  Future<String> mainGetApiServer({dynamic hint}) async => 'https://rdapi.fancr.top';
  @override
  String mainZhidieUpdateStatus({dynamic hint}) => '{"current_build":53}';
}

void main() {
  testWidgets('同意后限频上报固定字段，换号不继承，撤回同意后不补发', (tester) async {
    final binding = _Binding();
    platformFFI.setBindingForTesting(binding);
    ZhidieConnectionDiagnostic? start() => ZhidieConnectionDiagnostic.start(file: true);
    expect(start(), isNull);
    await tester.pumpWidget(const MaterialApp(home: Scaffold(body: ZhidieDiagnosticSetting())));
    await tester.tap(find.byType(Switch));
    await tester.pumpAndSettle();
    final requests = <http.Request>[];
    await http.runWithClient(() async {
      final attempt = start()!;
      attempt.message({'type': 'input-password', 'title': 'Connection Error'});
      for (var i = 0; i < 2; i++) {
        attempt.message({'type': 'error', 'title': 'Connection Error',
          'text': 'Failed to connect via relay server: private detail',
          'id': 'private-id', 'path': '/private/name.txt'});
      }
      await tester.pump();
      binding.options['user_info'] = '{"name":"next-owner"}';
      expect(start(), isNull);
      binding.options['user_info'] = '{"name":"test-owner"}';
      await tester.tap(find.byType(Switch));
      await tester.pumpAndSettle();
      expect(start(), isNull);
      await tester.pump(const Duration(seconds: 31));
    }, () => MockClient((request) async {
      requests.add(request);
      throw http.ClientException('offline');
    }));
    expect(requests.single.url, Uri.https('rdapi.fancr.top', '/zhidie/connect/diagnostic'));
    expect(requests.single.followRedirects, isFalse);
    expect(jsonDecode(requests.single.body), {
      'stage': 'connect', 'reason': 'relay', 'mode': 'file',
      'os': Platform.isMacOS ? 'macos' : 'windows', 'build': 53,
    });
  }, skip: !Platform.isWindows && !Platform.isMacOS);
}

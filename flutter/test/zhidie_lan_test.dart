import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/zhidie/zhidie_lan.dart';
import 'package:flutter_hbb/zhidie/zhidie_servers.dart';
import 'package:flutter_test/flutter_test.dart';

class _Binding extends Fake implements RustdeskImpl {
  final tokens = <String>[];
  final replies = <Completer<String>>[];
  final options = <String, String>{};

  @override
  String translate({required String name, required String locale, dynamic hint}) => name;

  @override
  String mainGetLocalOption({required String key, dynamic hint}) =>
      key == kOptionEnableFlutterHttpOnRust ? 'Y' : options[key] ?? '';

  @override
  String getLocalFlutterOption({required String k, dynamic hint}) => '';

  @override
  bool isIncomingOnly({dynamic hint}) => false;

  @override
  bool isDisableAccount({dynamic hint}) => false;

  @override
  bool isDisableAb({dynamic hint}) => true;

  @override
  bool isDisableGroupPanel({dynamic hint}) => true;

  @override
  bool mainIsInstalled({dynamic hint}) => true;

  @override
  String mainZhidieSshList({required String id, dynamic hint}) =>
      '[{"name":"测试服务器","host":"server.example","status":"untested"}]';

  @override
  String mainGetOptionSync({required String key, dynamic hint}) =>
      options[key] ?? '';

  @override
  Future<void> mainSetOption(
      {required String key, required String value, dynamic hint}) async {
    options[key] = value;
  }

  @override
  Future<String> mainGetApiServer({dynamic hint}) async => 'https://example.com';

  @override
  Future<void> mainHttpRequest(
      {required String url, required String method, String? body,
      required String header, dynamic hint}) async {
    expect(Uri.parse(url).path, '/zhidie/lan/join');
    tokens.add(jsonDecode(header)['Authorization'] as String);
    replies.add(Completer<String>());
  }

  @override
  Future<String?> mainGetHttpStatus({required String url, dynamic hint}) =>
      replies.last.future;
}

String _result(int status, Map<String, String> body) => jsonEncode({
  'status_code': status,
  'headers': {'content-type': 'application/json'},
  'body': jsonEncode(body),
});

void main() {
  final binding = _Binding();
  setUpAll(() async {
    isTest = true;
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
  });

  setUp(() {
    binding.tokens.clear();
    binding.replies.clear();
    binding.options
      ..clear()
      ..['access_token'] = 'first-token'
      ..['zhidie-lan-status'] = '{"state":"NeedsLogin"}';
    gFFI.userModel.userName.value = 'first';
  });

  Future<void> startJoin(WidgetTester tester) async {
    await tester.pumpWidget(const MaterialApp(home: ZhidieLanDialog()));
    await tester.tap(find.byType(Switch));
    await tester.pump();
    expect(tester.widget<Switch>(find.byType(Switch)).value, isTrue);
    expect(binding.tokens, ['Bearer first-token']);
  }

  testWidgets('加入期间可以关闭，自动轮询不重复发请求，迟到授权作废', (tester) async {
    await startJoin(tester);
    await tester.pump(const Duration(seconds: 4));
    expect(binding.tokens, ['Bearer first-token']);
    final control = find.byType(Switch);
    expect(tester.widget<Switch>(control).onChanged, isNotNull);
    await tester.tap(control);
    await tester.pump();
    expect(tester.widget<Switch>(control).value, isFalse);
    binding.replies.single.complete(_result(200, {'authkey': 'old-key'}));
    await tester.pump();
    expect(binding.options['zhidie-lan-auth'], isNull);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('切换账号后丢弃旧授权，新账号加入失败时显示原因', (tester) async {
    await startJoin(tester);
    binding.options['access_token'] = 'second-token';
    gFFI.userModel.userName.value = 'second';
    await tester.pump(const Duration(seconds: 2));
    expect(binding.tokens, ['Bearer first-token']);
    binding.replies.single.complete(_result(200, {'authkey': 'old-key'}));
    await tester.pump();
    expect(binding.options['zhidie-lan-auth'], isNull);
    await tester.pump(const Duration(seconds: 2));
    expect(binding.tokens, ['Bearer first-token', 'Bearer second-token']);
    binding.replies.last.complete(_result(403, {'error': '虚拟局域网暂未开通'}));
    await tester.pumpAndSettle();
    expect(find.text('虚拟局域网暂未开通'), findsOneWidget);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('设备持续在线时，打开局域网立即启用服务器 SSH 表单', (tester) async {
    await tester.pumpWidget(const MaterialApp(home: Scaffold(
      body: SingleChildScrollView(
        child: ZhidieServersPanel(devices: [('42', '云电脑', true)]),
      ),
    )));
    final address = find.byWidgetPredicate((widget) =>
        widget is TextField && widget.decoration?.hintText == '地址（域名或 IP）');
    final testConnection = find.widgetWithText(TextButton, '测试连接');
    expect(tester.widget<TextField>(address).enabled, isFalse);
    expect(tester.widget<TextButton>(testConnection).onPressed, isNull);

    await tester.tap(find.text('打开虚拟局域网'));
    await tester.pumpAndSettle();
    await tester.tap(find.byType(Switch));
    await tester.pump();
    binding.replies.single.complete(_result(200, {'authkey': 'key'}));
    await tester.pumpAndSettle();
    await tester.tap(find.text('关闭'));
    await tester.pumpAndSettle();

    expect(find.text('打开虚拟局域网'), findsNothing);
    expect(tester.widget<TextField>(address).enabled, isTrue);
    expect(tester.widget<TextButton>(testConnection).onPressed, isNotNull);
    await tester.pumpWidget(const SizedBox.shrink());
  });
}

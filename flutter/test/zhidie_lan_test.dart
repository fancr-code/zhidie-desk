import 'dart:async';
import 'dart:convert';
import 'dart:io' show Platform;

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/zhidie/zhidie_addon_intro.dart';
import 'package:flutter_hbb/zhidie/zhidie_enroll.dart';
import 'package:flutter_hbb/zhidie/zhidie_lan.dart';
import 'package:flutter_hbb/zhidie/zhidie_servers.dart';
import 'package:flutter_test/flutter_test.dart';

class _Binding extends Fake implements RustdeskImpl {
  final tokens = <String>[];
  final replies = <Completer<String>>[];
  final inboundBodies = <String?>[];
  final inboundReplies = <Future<String?>>[];
  final options = <String, String>{};

  @override
  String translate({required String name, required String locale, dynamic hint}) => name;

  @override
  String mainGetLocalOption({required String key, dynamic hint}) =>
      key == kOptionEnableFlutterHttpOnRust ? 'Y' : options[key] ?? '';

  @override
  String getLocalFlutterOption({required String k, dynamic hint}) => '';

  @override
  bool isIncomingOnly({dynamic hint}) => incomingOnly;
  bool incomingOnly = false;

  @override
  bool isDisableAccount({dynamic hint}) => false;

  @override
  bool isDisableAb({dynamic hint}) => true;

  @override
  bool isDisableGroupPanel({dynamic hint}) => true;

  @override
  bool mainIsInstalled({dynamic hint}) => true;

  @override
  Future<String> mainZhidieBoundName({dynamic hint}) async => '';

  @override
  Future<String> mainZhidieEnroll({required String code, required String name,
      dynamic hint}) async => throw StateError('offline');

  @override
  String mainZhidieSshList({required String id, dynamic hint}) =>
      '[{"name":"测试服务器","host":"server.example","status":"untested"}]';

  @override
  String mainGetOptionSync({required String key, dynamic hint}) =>
      options[key] ?? '';

  @override
  Future<void> mainSetLocalOption(
      {required String key, required String value, dynamic hint}) async {
    options[key] = value;
  }

  @override
  Future<void> mainSetOption(
      {required String key, required String value, dynamic hint}) async {
    if (key == 'zhidie-lan-component') {
      if ((options['zhidie-lan-result'] ?? '').isNotEmpty) return;
      if (value == 'install') options['zhidie-lan-present'] = 'Y';
      if (value == 'uninstall') options.remove('zhidie-lan-present');
      if (value == 'stop') options['zhidie-lan-status'] = '{"state":"Stopped"}';
      return;
    }
    options[key] = value;
  }

  @override
  Future<String> mainGetApiServer({dynamic hint}) async => 'https://example.com';

  @override
  Future<void> mainHttpRequest(
      {required String url, required String method, String? body,
      required String header, dynamic hint}) async {
    if (Uri.parse(url).path == '/zhidie/lan/inbound') {
      inboundBodies.add(body);
      return;
    }
    expect(Uri.parse(url).path, '/zhidie/lan/join');
    tokens.add(jsonDecode(header)['Authorization'] as String);
    replies.add(Completer<String>());
  }

  @override
  Future<String?> mainGetHttpStatus({required String url, dynamic hint}) {
    if (Uri.parse(url).path == '/zhidie/lan/inbound') {
      return inboundReplies.isEmpty
          ? Future.value(_result(404, {}))
          : inboundReplies.removeAt(0);
    }
    return replies.last.future;
  }
}

String _result(int status, Map<String, Object> body) => jsonEncode({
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
    binding.incomingOnly = false;
    binding.tokens.clear();
    binding.replies.clear();
    binding.inboundBodies.clear();
    binding.inboundReplies.clear();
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

  testWidgets('Mac 首次开启需要授权，取消时不开启或向平台申请密钥', (tester) async {
    binding.options['zhidie-lan-result'] = 'cancelled';
    await tester.pumpWidget(const MaterialApp(home: ZhidieLanDialog()));
    expect(find.textContaining('管理员密码'), findsOneWidget);
    await tester.tap(find.byType(Switch));
    await tester.pumpAndSettle();
    expect(find.text('已取消管理员授权'), findsOneWidget);
    expect(tester.widget<Switch>(find.byType(Switch)).value, isFalse);
    expect(binding.tokens, isEmpty);
    await tester.pumpWidget(const SizedBox.shrink());
  }, skip: !Platform.isMacOS);

  testWidgets('Mac 提示组网冲突，关闭后可卸载组件', (tester) async {
    binding.options['zhidie-lan-present'] = 'Y';
    binding.options['zhidie-lan-status'] = '{"state":"Stopped","conflict":true}';
    await tester.pumpWidget(const MaterialApp(home: ZhidieLanDialog()));
    expect(find.textContaining('可能与虚拟局域网冲突'), findsOneWidget);
    final uninstall = find.text('卸载局域网组件');
    await tester.ensureVisible(uninstall);
    await tester.tap(uninstall);
    await tester.pumpAndSettle();
    expect(find.textContaining('管理员密码'), findsOneWidget);
    expect(binding.tokens, isEmpty);
    await tester.pumpWidget(const SizedBox.shrink());
  }, skip: !Platform.isMacOS);

  testWidgets('Mac 关闭未确认时保留开关和重试，到期仍能关闭及卸载', (tester) async {
    ZhidieAddons.state.value = const ZhidieAddonState(known: true);
    addTearDown(() => ZhidieAddons.state.value = const ZhidieAddonState());
    binding.options.addAll({
      'zhidie-lan-present': 'Y',
      'zhidie-lan': 'Y',
      'zhidie-lan-status': '{"state":"Running"}',
      'zhidie-lan-result': 'failed',
    });
    await tester.pumpWidget(const MaterialApp(home: ZhidieLanDialog()));
    final control = find.byType(Switch);
    await tester.tap(control);
    await tester.pumpAndSettle();
    expect(tester.widget<Switch>(control).value, isTrue);
    expect(find.text('关闭未确认'), findsOneWidget);
    binding.options['zhidie-lan-result'] = '';
    await tester.tap(find.text('立即重试'));
    await tester.pumpAndSettle();
    expect(tester.widget<Switch>(control).value, isFalse);
    expect(tester.widget<Switch>(control).onChanged, isNull);
    expect(find.text('卸载局域网组件'), findsOneWidget);
    expect(binding.tokens, isEmpty);
    await tester.pumpWidget(const SizedBox.shrink());
  }, skip: !Platform.isMacOS);

  testWidgets('Mac 切换用户或停止未确认时保留开启意愿，恢复后再协调账号', (tester) async {
    binding.options.addAll({
      'zhidie-lan-present': 'Y',
      'zhidie-lan': 'Y',
      'zhidie-lan-account-changed': 'Y',
    });
    for (final state in ['NotConsoleUser', 'Unavailable', 'Running']) {
      binding.options['zhidie-lan-status'] = '{"state":"$state"}';
      if (state == 'Running') binding.options['zhidie-lan-result'] = 'failed';
      await zhidieStopLoggedOutCustomerLan();
      expect(ZhidieLanStatus.read().state, state);
      expect(binding.options['zhidie-lan'], 'Y');
      expect(binding.options['zhidie-lan-stop-pending'], isNot('Y'));
      expect(binding.tokens, isEmpty);
    }
    expect(binding.options['zhidie-lan-signed-out'], isNot('Y'));
    binding.options['zhidie-lan-result'] = '';
    await gFFI.userModel.reset();
    // Signed out while the service is down: it must not resume this account when it comes back.
    for (final state in ['Unavailable', 'NotConsoleUser']) {
      binding.options.remove('zhidie-lan-signed-out');
      binding.options['zhidie-lan-status'] = '{"state":"$state"}';
      await zhidieStopLoggedOutCustomerLan();
      expect(binding.options['zhidie-lan-signed-out'], 'Y');
      expect(binding.options['zhidie-lan'], 'Y');
    }
    binding.options['zhidie-lan-status'] = '{"state":"Running"}';
    await zhidieStopLoggedOutCustomerLan();
    expect(ZhidieLanStatus.read().state, 'Stopped');
    expect(binding.options['zhidie-lan'], 'Y');
  }, skip: !Platform.isMacOS);

  testWidgets('Mac 切回用户后打开已停止的局域网只申请一次加入', (tester) async {
    binding.options.addAll({
      'access_token': 'return-token',
      'zhidie-lan-present': 'Y',
      'zhidie-lan': 'Y',
      'zhidie-lan-status': '{"state":"Stopped"}',
    });
    await tester.pumpWidget(const MaterialApp(home: ZhidieLanDialog()));
    await tester.pump(const Duration(seconds: 4));
    expect(binding.tokens, ['Bearer return-token']);
    binding.replies.single.complete(_result(200, {'authkey': 'fresh-key'}));
    await tester.pumpAndSettle();
    await tester.pumpWidget(const SizedBox.shrink());
  }, skip: !Platform.isMacOS);

  testWidgets('Mac 退出账号后重新加入，成功才解除旧节点的恢复限制', (tester) async {
    for (final failure in ['failed', '']) {
      binding.options.addAll({
        'access_token': 'token-$failure',
        'zhidie-lan-present': 'Y',
        'zhidie-lan': 'Y',
        'zhidie-lan-signed-out': 'Y',
        'zhidie-lan-join-result': failure,
        'zhidie-lan-status': '{"state":"Stopped"}',
      });
      await tester.pumpWidget(const MaterialApp(home: ZhidieLanDialog()));
      await tester.pump(const Duration(seconds: 4));
      expect(binding.tokens.last, 'Bearer token-$failure');
      expect(binding.options['zhidie-lan-signed-out'], 'Y');
      binding.replies.last.complete(_result(200, {'authkey': 'fresh-key'}));
      await tester.pumpAndSettle();
      expect(binding.options['zhidie-lan-signed-out'], failure.isEmpty ? '' : 'Y');
      await tester.pumpWidget(const SizedBox.shrink());
    }
  }, skip: !Platform.isMacOS);

  Future<void> openLan(WidgetTester tester) async {
    binding.options['zhidie-lan'] = 'Y';
    binding.options['zhidie-lan-status'] = '{"state":"Running"}';
    await tester.pumpWidget(const MaterialApp(home: ZhidieLanDialog()));
    await tester.pumpAndSettle();
  }

  testWidgets('云电脑连接开关显示平台值，保存失败保留原值并提示原因', (tester) async {
    final save = Completer<String?>();
    binding.inboundReplies
      ..add(Future.value(_result(200, {'mode': 'ssh'})))
      ..add(save.future);
    await openLan(tester);
    expect(find.text('允许云电脑访问我的电脑'), findsOneWidget);
    expect(find.textContaining('用 SSH 还要在电脑上打开它'), findsOneWidget);
    final control = find.byType(Switch).at(1);
    expect(tester.widget<Switch>(control).value, isTrue);
    await tester.ensureVisible(control);
    await tester.tap(control);
    await tester.pump();
    expect(binding.inboundBodies, ['{}', '{"mode":"off"}']);
    expect(tester.widget<Switch>(control).value, isTrue);
    expect(tester.widget<Switch>(control).onChanged, isNull);
    expect(find.byType(CircularProgressIndicator), findsOneWidget);
    save.complete(_result(403, {'error': '暂时无法修改连接权限'}));
    await tester.pumpAndSettle();
    expect(tester.widget<Switch>(control).value, isTrue);
    expect(tester.widget<Switch>(control).onChanged, isNotNull);
    expect(find.text('暂时无法修改连接权限'), findsOneWidget);
    binding.inboundReplies.add(Future.value(_result(200, {'mode': 'ssh'})));
    await tester.tap(control);
    await tester.pumpAndSettle();
    expect(find.text('暂时无法修改连接权限'), findsNothing);
    expect(tester.widget<Switch>(control).value, isTrue);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('保存云电脑连接设置没有收到回复时重新读取平台值', (tester) async {
    binding.inboundReplies
      ..add(Future.value(_result(200, {'mode': 'off'})))
      ..add(Future.value(null))
      ..add(Future.value(_result(200, {'mode': 'ssh'})));
    await openLan(tester);
    final control = find.byType(Switch).at(1);
    expect(tester.widget<Switch>(control).value, isFalse);
    await tester.ensureVisible(control);
    await tester.tap(control);
    await tester.pumpAndSettle();
    expect(binding.inboundBodies, ['{}', '{"mode":"ssh"}', '{}']);
    expect(tester.widget<Switch>(control).value, isTrue);
    expect(find.textContaining('用 SSH 还要在电脑上打开它'), findsOneWidget);
    expect(find.text('未收到保存回复'), findsNothing);

    const saved = '设置已保存，但局域网规则还没更新，平台会自动重试';
    binding.inboundReplies
      ..add(Future.value(null))
      ..add(Future.value(_result(200, {'mode': 'off', 'pending': true})));
    await tester.tap(control);
    await tester.pumpAndSettle();
    expect(tester.widget<Switch>(control).value, isFalse);
    expect(find.text(saved), findsOneWidget);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('放通全部端口要先确认，取消时不改设置', (tester) async {
    binding.inboundReplies
      ..add(Future.value(_result(200, {'mode': 'ssh'})))
      ..add(Future.value(_result(200, {'mode': 'all'})))
      ..add(Future.value(_result(200, {'mode': 'ssh'})));
    await openLan(tester);
    final all = find.byType(Switch).at(2);
    for (final (choice, value) in [('取消', false), ('放通', true)]) {
      await tester.ensureVisible(all);
      await tester.tap(all);
      await tester.pumpAndSettle();
      expect(find.text('放通全部端口？'), findsOneWidget);
      await tester.tap(find.text(choice));
      await tester.pumpAndSettle();
      expect(tester.widget<Switch>(all).value, value);
    }
    await tester.tap(all);
    await tester.pumpAndSettle();
    expect(tester.widget<Switch>(all).value, isFalse);
    expect(binding.inboundBodies, ['{}', '{"mode":"all"}', '{"mode":"ssh"}']);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('读取云电脑连接设置期间和平台返回 404 后都隐藏开关', (tester) async {
    final read = Completer<String?>();
    binding.inboundReplies.add(read.future);
    await openLan(tester);
    expect(binding.inboundBodies, ['{}']);
    expect(find.byType(Switch), findsOneWidget);
    read.complete(_result(404, {}));
    await tester.pumpAndSettle();
    expect(find.text('允许云电脑访问我的电脑'), findsNothing);
    expect(find.byType(Switch), findsOneWidget);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('局域网页列出服务器并说明托盘显示范围', (tester) async {
    binding.options['zhidie-lan'] = 'Y';
    binding.options['zhidie-lan-status'] = '{"state":"Running","ip":"100.80.0.1",'
        '"peers":[{"name":"zd-42","ip":"100.80.0.2"},{"name":"server","ip":"100.80.0.3"}]}';
    await tester.pumpWidget(const MaterialApp(home: ZhidieLanDialog()));
    expect(find.text('我的设备（托盘仅显示本机和云电脑的地址）'), findsOneWidget);
    expect(find.text('云电脑 42'), findsOneWidget);
    expect(find.text('server'), findsOneWidget);
    await tester.pumpWidget(const SizedBox.shrink());
  }, skip: !Platform.isWindows);

  testWidgets('被控端空状态轮询保留原提示，只有开关变化也会更新', (tester) async {
    binding.incomingOnly = true;
    binding.options['zhidie-lan-status'] = '';
    await tester.pumpWidget(const MaterialApp(home: ZhidieLanHostLine()));
    final line = find.text('局域网：未加入');
    final original = tester.widget(line);
    await tester.pump(const Duration(seconds: 2));
    expect(tester.widget(line), same(original));
    binding.options['zhidie-lan'] = 'Y';
    await tester.pump(const Duration(seconds: 2));
    expect(find.text('局域网：正在启动…'), findsOneWidget);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('加入期间可以关闭，自动轮询不重复发请求，迟到授权作废', (tester) async {
    await startJoin(tester);
    await tester.pump(const Duration(seconds: 4));
    expect(binding.tokens, ['Bearer first-token']);
    final control = find.byType(Switch);
    expect(tester.widget<Switch>(control).onChanged, isNotNull);
    binding.options['zhidie-lan-auth'] = 'unused';
    await tester.tap(control);
    await tester.pump();
    expect(tester.widget<Switch>(control).value, isFalse);
    expect(binding.options['zhidie-lan-auth'], isEmpty);
    binding.replies.single.complete(_result(200, {'authkey': 'old-key'}));
    await tester.pump();
    expect(binding.options['zhidie-lan-auth'], isEmpty);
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
    expect(find.text('虚拟局域网暂未开通，请联系客服'), findsOneWidget);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('加入失败不再显示正在加入，可立即重试', (tester) async {
    await startJoin(tester);
    binding.replies.single.complete(_result(503, {'error': 'network error: private details'}));
    await tester.pumpAndSettle();
    expect(find.text('加入失败'), findsOneWidget);
    expect(find.text('正在加入…'), findsNothing);
    expect(find.text('网络连接失败，请检查网络后重试'), findsOneWidget);
    expect(find.textContaining('private details'), findsNothing);
    await tester.tap(find.text('立即重试'));
    await tester.pump();
    expect(binding.tokens, ['Bearer first-token', 'Bearer first-token']);
    binding.replies.last.complete(_result(200, {'authkey': 'new-key'}));
    await tester.pumpAndSettle();
    expect(find.text('立即重试'), findsNothing);
    expect(find.text('加入失败'), findsNothing);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('Windows 换号后自动重新加入，服务确认新账号前隐藏旧节点', (tester) async {
    binding.options['zhidie-lan'] = 'Y';
    binding.options['zhidie-lan-user'] = 'first-a7937b';
    binding.options['zhidie-lan-status'] = '{"state":"Running","ip":"100.88.0.1"}';
    gFFI.userModel.userName.value = 'Third.Test';
    binding.options['access_token'] = 'third-token';
    tester.binding.addPostFrameCallback((_) => ZhidieAddons.refreshAfterLogin());
    await tester.pumpWidget(const MaterialApp(home: ZhidieLanDialog()));
    expect(binding.tokens, ['Bearer third-token']);
    binding.replies.single.complete(_result(200, {'user': 'third-test-1a60c7'}));
    await tester.pump(const Duration(seconds: 4));
    expect(find.text('100.88.0.1'), findsNothing);
    expect(binding.tokens, hasLength(1));
    binding.options['zhidie-lan-user'] = 'third-test-1a60c7';
    binding.options['zhidie-lan-status'] = '{"state":"Running","ip":"100.88.0.2"}';
    await tester.pump(const Duration(seconds: 2));
    expect(find.text('100.88.0.2'), findsOneWidget);
    await tester.pumpWidget(const SizedBox.shrink());
  }, skip: !Platform.isWindows);

  testWidgets('Windows 换号不打开已关闭的局域网，也不重复加入同一账号', (tester) async {
    binding.options['zhidie-lan-user'] = 'second-16367a';
    binding.options['zhidie-lan-status'] = '{"state":"Running"}';
    tester.binding.addPostFrameCallback((_) => ZhidieAddons.refreshAfterLogin());
    await tester.pumpWidget(const SizedBox.shrink());
    expect(binding.options['zhidie-lan'], isNull);
    binding.options['zhidie-lan'] = 'Y';
    binding.options['zhidie-lan-user'] = 'first-a7937b';
    tester.binding.addPostFrameCallback((_) => ZhidieAddons.refreshAfterLogin());
    await tester.pumpWidget(const SizedBox.shrink());
    expect(binding.tokens, isEmpty);
  }, skip: !Platform.isWindows);

  testWidgets('Windows 同一账号掉线后不打开弹窗也会重新加入，重复检查不会重复申请', (tester) async {
    binding.options
      ..['zhidie-lan-user'] = 'first-a7937b'
      ..['access_token'] = 'recovery-token'
      ..['zhidie-lan-status'] = '{"state":"NeedsLogin","ip":"","msg":"stopped"}';
    await tester.pumpWidget(const SizedBox.shrink());
    await zhidieRejoinWindowsLan();
    expect(binding.tokens, isEmpty);
    binding.options['zhidie-lan'] = 'Y';
    tester.binding.addPostFrameCallback((_) => zhidieRejoinWindowsLan());
    await tester.pumpWidget(const SizedBox.shrink());
    expect(binding.tokens, ['Bearer recovery-token']);
    binding.replies.single.complete(_result(200, {'user': 'first-a7937b'}));
    await tester.pump(const Duration(seconds: 15));
    await zhidieRejoinWindowsLan();
    expect(binding.tokens, hasLength(1));
    expect(binding.options['zhidie-lan-auth'], isNotEmpty);
  }, skip: !Platform.isWindows);

  testWidgets('申请入网时隐藏旧连接，失败后显示错误和重试入口', (tester) async {
    binding.options['zhidie-lan-status'] = '{"state":"Running","ip":"100.80.0.1",'
        '"peers":[{"name":"old-device","ip":"100.80.0.2"}]}';
    await startJoin(tester);
    expect(find.text('old-device'), findsNothing);
    binding.replies.single.complete(_result(503, {'error': 'network error'}));
    await tester.pumpAndSettle();
    expect(find.text('加入失败'), findsOneWidget);
    expect(find.text('立即重试'), findsOneWidget);
    expect(find.text('已连接'), findsNothing);
    expect(find.text('100.80.0.1'), findsNothing);
    expect(find.text('old-device'), findsNothing);
    await tester.pumpWidget(const SizedBox.shrink());
  }, skip: !Platform.isWindows);

  testWidgets('平台绑定抛出异常后可重试或取消', (tester) async {
    await tester.pumpWidget(const MaterialApp(home: Scaffold(body: ZhidieEnrollButton())));
    await tester.tap(find.text('绑定到云电脑平台'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('绑定'));
    await tester.pumpAndSettle();
    expect(find.text('绑定失败，请检查网络后重试'), findsOneWidget);
    expect(tester.widget<ElevatedButton>(
        find.widgetWithText(ElevatedButton, '绑定')).onPressed, isNotNull);
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    expect(find.text('平台绑定码'), findsNothing);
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
    final remove = find.widgetWithText(TextButton, '删除');
    await tester.ensureVisible(remove);
    await tester.tap(remove);
    await tester.pumpAndSettle();
    expect(find.textContaining('云电脑（ID 42）'), findsOneWidget);
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('移除失效设备后，保留设备的 SSH 地址不丢失', (tester) async {
    binding.options['zhidie-lan'] = 'Y';
    Future<void> panel({required bool includeOld}) => tester.pumpWidget(
        MaterialApp(home: Scaffold(body: SingleChildScrollView(
          child: ZhidieServersPanel(devices: [
            ('42', '云电脑', true),
            if (includeOld) ('43', '旧设备', true),
          ]),
        ))));
    await panel(includeOld: true);
    expect(find.text('旧设备'), findsOneWidget);
    await tester.tap(find.text('其他服务器（SSH）').first);
    await tester.pump();
    await tester.enterText(find.byWidgetPredicate((widget) =>
        widget is TextField && widget.decoration?.hintText == '地址（域名或 IP）'),
        'draft.example');
    await panel(includeOld: false);
    expect(find.text('旧设备'), findsNothing);
    expect(find.text('draft.example'), findsOneWidget);
    await tester.pumpWidget(const SizedBox.shrink());
  });
}

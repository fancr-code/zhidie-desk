import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/zhidie/zhidie_servers.dart';
import 'package:flutter_hbb/zhidie/zhidie_ssh.dart';
import 'package:flutter_test/flutter_test.dart';

import 'zhidie_ui_channels_test.dart' show setUpZhidieClientBinding;

void main() {
  setUpAll(setUpZhidieClientBinding);

  testWidgets('接入命令按返回时长过期，重新生成后只认新命令的有效期', (tester) async {
    int? seconds;
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: SingleChildScrollView(
      child: ZhidieLanServers(
        load: () async => '{"servers":[],"downloads":{},"install_url":"https://example.com/install.sh"}',
        generate: () async => jsonEncode({
          'command': '示例命令 $seconds',
          if (seconds != null) 'expires_in': seconds,
        }),
        remove: (_) async => '{}',
      ),
    ))));
    await tester.pumpAndSettle();
    Future<void> generate(int? ttl) async {
      seconds = ttl;
      await tester.tap(find.text('生成接入命令'));
      await tester.pumpAndSettle();
    }
    final copy = find.widgetWithText(TextButton, '复制命令');
    await generate(5);
    expect(find.textContaining('5 秒内有效'), findsOneWidget);
    await generate(120);
    await tester.pump(const Duration(seconds: 5));
    expect(find.textContaining('2 分钟内有效'), findsOneWidget);
    expect(find.text('示例命令 120'), findsOneWidget);
    await tester.pump(const Duration(minutes: 2));
    expect(find.text('接入命令已过期，请重新生成'), findsOneWidget);
    expect(find.text('示例命令 120'), findsNothing);
    expect(tester.widget<TextButton>(copy).onPressed, isNull);
    await generate(null);
    expect(find.text('无法确认接入命令有效期，请重新生成'), findsOneWidget);
    expect(find.textContaining('示例命令'), findsNothing);
    await generate(30);
    expect(tester.widget<TextButton>(copy).onPressed, isNotNull);
    expect(find.text('示例命令 30'), findsOneWidget);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('Linux LAN enrollment, address fill, and confirmed removal',
      (tester) async {
    const ip = '100.88.0.42';
    const command =
        'curl -fsSL https://dl.fancr.top/zhidie/lan/install.sh | sudo sh -s -- 12345678901234567890';
    final ssh = GlobalKey<ZhidieSshServersState>();
    final removed = <String>[];
    Completer<void>? refreshing;
    String? copied;
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        SystemChannels.platform, (call) async {
      if (call.method == 'Clipboard.setData') copied = call.arguments['text'];
      return null;
    });
    await tester.pumpWidget(MaterialApp(
      home: Scaffold(
        body: SingleChildScrollView(
          child: Column(children: [
            ZhidieLanServers(
              load: () async {
                await refreshing?.future;
                return jsonEncode({
                'servers': [
                  if (removed.isEmpty)
                    {
                      'id': 'srv-42',
                      'name': 'linux-server',
                      'ip': ip,
                      'online': true,
                      'state': 'suspended',
                      'delete_at': DateTime(2026, 12, 17).millisecondsSinceEpoch ~/ 1000,
                    },
                ],
                'downloads': {
                  'amd64': {'url': 'https://dl.fancr.top/zhidie/lan/amd64.tar.gz'},
                  'arm64': {'url': 'https://dl.fancr.top/zhidie/lan/arm64.tar.gz'},
                },
                'install_url': 'https://dl.fancr.top/zhidie/lan/install.sh',
                });
              },
              generate: () async => jsonEncode({
                'code': '12345678901234567890',
                'expires_in': 3600,
                'command': command,
              }),
              remove: (id) async {
                removed.add(id);
                return '{"ok":true}';
              },
              onFillAddress: (address) => ssh.currentState!.fillAddress(address),
            ),
            ZhidieSshServers(key: ssh, deviceId: 'cloud-pc', enabled: true),
          ]),
        ),
      ),
    ));
    await tester.pumpAndSettle();
    // Not the bare 「amd64」 / 「arm64」: side by side they were read as the same package twice.
    expect(find.text('Intel / AMD（x86_64）'), findsOneWidget);
    expect(find.text('ARM（aarch64）'), findsOneWidget);
    expect(find.text('amd64'), findsNothing);
    expect(find.text('服务器上已装其他虚拟局域网软件的，请先联系客服。'), findsOneWidget);
    expect(find.textContaining('7 天后删除'), findsNothing,
        reason: 'the deletion date shows on the paused server itself');
    expect(find.text('已暂停（2026 年 12 月 17 日删除）'), findsOneWidget);

    await tester.tap(find.text('生成接入命令'));
    await tester.pumpAndSettle();
    expect(find.text(command), findsOneWidget);
    expect(find.textContaining('1 小时内有效'), findsOneWidget);
    refreshing = Completer<void>();
    await tester.tap(find.text('刷新列表'));
    await tester.pump();
    expect(tester.widget<TextButton>(
        find.widgetWithText(TextButton, '复制命令')).onPressed, isNull);
    refreshing.complete();
    await tester.pumpAndSettle();
    await tester.tap(find.text('复制命令'));
    await tester.pumpAndSettle();
    expect(copied, command);

    await tester.tap(find.text('填入地址'));
    await tester.pumpAndSettle();
    final addressField = find.byWidgetPredicate(
        (widget) => widget is TextField && widget.decoration?.hintText == '地址（域名或 IP）');
    expect(tester.widget<TextField>(addressField).controller!.text, ip);

    await tester.tap(find.text('移出局域网'));
    await tester.pumpAndSettle();
    expect(removed, isEmpty);
    await tester.tap(find.text('确认移出'));
    await tester.pumpAndSettle();
    expect(removed, ['srv-42']);
    expect(find.text('linux-server'), findsNothing);
    await tester.pumpWidget(const SizedBox.shrink());
  });
}

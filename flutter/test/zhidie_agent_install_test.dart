import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/zhidie/zhidie_agent_link.dart';
import 'package:flutter_test/flutter_test.dart';

String status(String state,
        {bool wanted = false, String version = '', String error = ''}) =>
    jsonEncode(
        {'state': state, 'wanted': wanted, 'version': version, 'error': error});

void main() {
  testWidgets('显示安装进度，失败可重试，卸载需确认', (tester) async {
    var reply = status('none');
    final requests = <(String, bool)>[];
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: ZhidieAgentLink(
      devices: const [('11', '云电脑一')],
      protocolRegistered: () => false,
      requestInstallStatus: (_) async => reply,
      requestInstall: (id, uninstall) async {
        requests.add((id, uninstall));
        reply = uninstall ? status('none') : status('installing', wanted: true);
        return '{"ok":true}';
      },
    ))));
    await tester.pump();
    await tester.tap(find.text('安装'));
    await tester.pump();
    expect(requests, [('11', false)]);
    expect(find.text('正在安装…'), findsOneWidget);

    reply = status('failed', wanted: true, error: '安装包下载失败，请重试');
    await tester.pump(const Duration(seconds: 5));
    expect(find.text('安装包下载失败，请重试'), findsOneWidget);
    await tester.tap(find.text('重试'));
    await tester.pump();
    expect(requests, [('11', false), ('11', false)]);

    reply = status('installed', wanted: true, version: '1.10.0');
    await tester.pump(const Duration(seconds: 5));
    expect(find.text('已安装版本 1.10.0'), findsOneWidget);
    await tester.tap(find.text('卸载'));
    await tester.pumpAndSettle();
    expect(find.text('只卸载云端智能体程序，保留云电脑里的文件和数据。'), findsOneWidget);
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    expect(requests.length, 2);

    await tester.tap(find.text('卸载'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('确认卸载'));
    await tester.pumpAndSettle();
    expect(requests.last, ('11', true));
    expect(find.text('安装'), findsOneWidget);
  });

  testWidgets('只显示所选云电脑的状态', (tester) async {
    final first = Completer<String>();
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: ZhidieAgentLink(
      devices: const [('11', '云电脑一'), ('22', '云电脑二')],
      protocolRegistered: () => true,
      requestInstallStatus: (id) => id == '11'
          ? first.future
          : Future.value(status('installed', wanted: true, version: '2.0.0')),
    ))));
    await tester.tap(find.text('云电脑一'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('云电脑二').last);
    await tester.pumpAndSettle();
    first.complete(status('none'));
    await tester.pumpAndSettle();
    expect(find.text('已安装版本 2.0.0'), findsOneWidget);
    expect(find.text('打开知迭智能体'), findsOneWidget);
    expect(find.text('安装'), findsNothing);
  });
}

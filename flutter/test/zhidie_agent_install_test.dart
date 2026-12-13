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
  testWidgets('没装桌面应用时给开通账号下载按钮，点了打开下载地址', (tester) async {
    const url = 'https://dl.fancr.top/zhidie/agent/ZhidieAgent-0.1.0-x64-setup.exe';
    var registered = false;
    final opened = <Uri>[];
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: ZhidieAgentLink(
      devices: const [('11', '云电脑一')],
      protocolRegistered: () => registered,
      requestInstallStatus: (_) async => jsonEncode({
        'state': 'installed', 'wanted': true, 'version': '0.1.2', 'error': '',
        'desktop': {'version': '0.1.0', 'url': url},
      }),
      openAgent: (uri) async {
        opened.add(uri);
        return true;
      },
    ))));
    await tester.pump();
    expect(find.text('这台电脑还没有安装知迭智能体。下载并安装后回到这里，会自动识别。'), findsOneWidget);
    expect(find.text('联系知迭客服'), findsNothing);
    expect(find.text('打开知迭智能体'), findsNothing);
    await tester.tap(find.text('下载知迭智能体 0.1.0'));
    await tester.pump();
    expect(opened, [Uri.parse(url)]);

    registered = true;
    await tester.tap(find.text('已安装，重新检测'));
    await tester.pump();
    expect(find.textContaining('下载知迭智能体'), findsNothing);
    expect(find.text('打开知迭智能体'), findsOneWidget);
  });

  testWidgets('换到没有授权的云电脑后，上一台带来的下载按钮不再显示', (tester) async {
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: ZhidieAgentLink(
      devices: const [('11', '云电脑一'), ('22', '云电脑二')],
      protocolRegistered: () => false,
      requestInstallStatus: (id) async => id == '11'
          ? jsonEncode({
              'state': 'none', 'wanted': false, 'version': '', 'error': '',
              'desktop': {'version': '0.1.0', 'url': 'https://dl.fancr.top/zhidie/agent/setup.exe'},
            })
          : '{"error":"这台云电脑未获授权"}',
    ))));
    await tester.pump();
    expect(find.text('下载知迭智能体 0.1.0'), findsOneWidget);
    await tester.tap(find.byType(DropdownButton<String>));
    await tester.pumpAndSettle();
    await tester.tap(find.text('云电脑二').last);
    await tester.pumpAndSettle();
    expect(find.text('这台云电脑未获授权，请确认租期或联系客服'), findsOneWidget);
    expect(find.textContaining('下载知迭智能体'), findsNothing);
    // The status is unknown here, so the page does not tell the customer to subscribe.
    expect(find.text('这台电脑还没有安装知迭智能体。'), findsOneWidget);
    expect(find.textContaining('开通云端智能体后'), findsNothing);
  });

  test('下载地址只接受自家下载站的 HTTPS 地址', () {
    expect(zhidieAgentDownloadUri('https://dl.fancr.top/zhidie/agent/setup.exe'), isNotNull);
    for (final url in [
      'http://dl.fancr.top/setup.exe',
      'https://dl.fancr.top.example.com/setup.exe',
      'https://example.com/setup.exe',
      'https://user@dl.fancr.top/setup.exe',
      'https://dl.fancr.top:8443/setup.exe',
      'https://dl.fancr.top/setup.exe?next=https://example.com',
      'file:///C:/setup.exe',
      'zhidie-agent://open',
      '',
    ]) {
      expect(zhidieAgentDownloadUri(url), isNull, reason: url);
    }
  });

  testWidgets('平台给的下载地址不是自家下载站时不显示下载按钮', (tester) async {
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: ZhidieAgentLink(
      devices: const [('11', '云电脑一')],
      protocolRegistered: () => false,
      requestInstallStatus: (_) async => jsonEncode({
        'state': 'none', 'wanted': false, 'version': '', 'error': '',
        'desktop': {'version': '9.9.9', 'url': 'https://example.com/setup.exe'},
      }),
    ))));
    await tester.pump();
    expect(find.textContaining('下载知迭智能体'), findsNothing);
    expect(find.text('这台电脑还没有安装知迭智能体。开通云端智能体后，可以在这里下载。'), findsOneWidget);
  });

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

  testWidgets('安装状态连续查询失败才退避到 30 秒，成功后恢复 5 秒', (tester) async {
    var reads = 0;
    var reply = status('installing', wanted: true);
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: ZhidieAgentLink(
      devices: const [('11', '云电脑一')],
      protocolRegistered: () => true,
      requestInstallStatus: (_) async {
        reads++;
        return reply;
      },
    ))));
    await tester.pump();
    reply = '{}';
    await tester.pump(const Duration(seconds: 5));
    await tester.pump(const Duration(seconds: 5));
    expect(reads, 3);
    reply = status('installing', wanted: true);
    await tester.pump(const Duration(seconds: 29));
    expect(reads, 3);
    await tester.pump(const Duration(seconds: 1));
    expect(reads, 4);
    reply = status('installed', wanted: true, version: '2.0.0');
    await tester.pump(const Duration(seconds: 5));
    expect(find.text('已安装版本 2.0.0'), findsOneWidget);
  });

  testWidgets('提交安装时不能重试查询，提交后可立即刷新', (tester) async {
    final submit = Completer<String>();
    var submissions = 0;
    var reply = status('none');
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: ZhidieAgentLink(
      devices: const [('11', '云电脑一')],
      protocolRegistered: () => true,
      requestInstallStatus: (_) async => reply,
      requestInstall: (_, __) => ++submissions == 1 ? Future.value('{}') : submit.future,
    ))));
    await tester.pump();
    reply = '{}';
    await tester.tap(find.text('安装'));
    await tester.pump();
    await tester.tap(find.text('安装'));
    await tester.pump();
    expect(find.text('正在提交…'), findsOneWidget);
    expect(tester.widget<TextButton>(find.widgetWithText(TextButton, '重试')).onPressed, isNull);
    submit.complete('{"ok":true}');
    await tester.pump();
    expect(find.text('正在提交…'), findsNothing);
    reply = status('installed', wanted: true, version: '2.0.0');
    await tester.tap(find.text('重试'));
    await tester.pump();
    expect(find.text('已安装版本 2.0.0'), findsOneWidget);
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

  testWidgets('切换通讯录后可打开新设备，旧设备的迟到票据不会启动', (tester) async {
    final first = Completer<String>();
    final opened = <String?>[];
    Future<void> showDevice(String id) async {
      await tester.pumpWidget(MaterialApp(home: Scaffold(body: ZhidieAgentLink(
        devices: [(id, '云电脑$id')],
        protocolRegistered: () => true,
        requestInstallStatus: (_) async => status('installed', wanted: true),
        requestTicket: (device) => device == '11'
            ? first.future : Future.value('{"ticket":"second"}'),
        openAgent: (uri) async {
          opened.add(uri.queryParameters['device']);
          return true;
        },
      ))));
      await tester.pump();
    }

    await showDevice('11');
    await tester.tap(find.text('打开知迭智能体'));
    await tester.pump();
    await showDevice('22');
    await tester.tap(find.text('打开知迭智能体'));
    await tester.pump();
    first.complete('{"ticket":"first"}');
    await tester.pumpAndSettle();
    expect(opened, ['22']);
  });
}

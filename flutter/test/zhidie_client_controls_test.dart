import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/zhidie/zhidie_addon_intro.dart';
import 'package:flutter_hbb/zhidie/zhidie_agent_link.dart';
import 'package:flutter_hbb/zhidie/zhidie_update.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  Future<String> installed(String _) async =>
      '{"wanted":true,"state":"installed","version":"1.0.0","error":""}';

  testWidgets('取票后用编码后的票据打开所选云电脑', (tester) async {
    const ticket = 'a+/=?&%#中文';
    final reply = Completer<String>();
    String? requestedDevice;
    Uri? launched;
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: ZhidieAgentLink(
      devices: const [('11', '云电脑一'), ('22', '云电脑二')],
      protocolRegistered: () => true,
      requestInstallStatus: installed,
      requestTicket: (id) {
        requestedDevice = id;
        return reply.future;
      },
      openAgent: (uri) async {
        launched = uri;
        return true;
      },
    ))));
    await tester.tap(find.text('云电脑一'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('云电脑二').last);
    await tester.pumpAndSettle();
    await tester.tap(find.text('打开知迭智能体'));
    await tester.pump();
    expect(requestedDevice, '22');
    expect(launched, isNull);
    reply.complete(jsonEncode({'ticket': ticket}));
    await tester.pumpAndSettle();
    expect(launched.toString(),
        'zhidie-agent://open?device=22&ticket=a%2B%2F%3D%3F%26%25%23%E4%B8%AD%E6%96%87');
    expect(launched?.queryParameters['ticket'], ticket);
    expect(find.textContaining(ticket), findsNothing);
  });

  for (final (reply, message) in [
    ('{"error":"此账号尚未开通"}', '此账号尚未开通'),
    ('{"error":"请先登录"}', '请先登录'),
    ('{}', '网络错误，请稍后再试'),
  ]) {
    testWidgets('取票失败时显示「$message」且不启动', (tester) async {
      var launches = 0;
      await tester.pumpWidget(MaterialApp(home: Scaffold(body: ZhidieAgentLink(
        devices: const [('11', '云电脑一')],
        protocolRegistered: () => true,
        requestInstallStatus: installed,
        requestTicket: (_) async => reply,
        openAgent: (_) async {
          launches++;
          return true;
        },
      ))));
      await tester.pump();
      await tester.tap(find.text('打开知迭智能体'));
      await tester.pumpAndSettle();
      expect(find.text(message), findsOneWidget);
      expect(launches, 0);
    });
  }

  testWidgets('协议未注册时显示客服且不调用启动程序', (tester) async {
    final original = ZhidieAddons.state.value;
    addTearDown(() => ZhidieAddons.state.value = original);
    ZhidieAddons.state.value = const ZhidieAddonState(wechat: 'zhidie-test');
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: ZhidieAgentLink(
      devices: const [('11', '云电脑一')],
      protocolRegistered: () => false,
      requestInstallStatus: installed,
      requestTicket: (_) async => throw StateError('unexpected ticket request'),
      openAgent: (uri) async => throw StateError('unexpected launch'),
    ))));
    await tester.pump();
    expect(find.text('这台电脑还没有安装知迭智能体。开通云端智能体后，可以在这里下载。'), findsOneWidget);
    expect(find.textContaining('即将推出'), findsNothing);
    expect(find.textContaining('下载知迭智能体'), findsNothing);
    expect(find.text('联系知迭客服'), findsOneWidget);
    expect(find.text('打开知迭智能体'), findsNothing);
  });

  test('更新弹窗显示以构建号为补丁位的版本号和第 N 版', () {
    expect(zhidieUpdateOfferTitle('1.5.40', '40'), '发现新版本 v1.5.40（第 40 版）');
    expect(zhidieUpdateVersionLabel('1.5.39', '39'), 'v1.5.39（第 39 版）');
  });
}

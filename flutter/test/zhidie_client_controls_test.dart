import 'package:flutter/material.dart';
import 'package:flutter_hbb/zhidie/zhidie_addon_intro.dart';
import 'package:flutter_hbb/zhidie/zhidie_agent_link.dart';
import 'package:flutter_hbb/zhidie/zhidie_update.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  testWidgets('已注册协议时打开所选云电脑', (tester) async {
    Uri? launched;
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: ZhidieAgentLink(
      devices: const [('11', '云电脑一'), ('22', '云电脑二')],
      protocolRegistered: () => true,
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
    await tester.pumpAndSettle();
    expect(launched.toString(), 'zhidie-agent://open?device=22');
  });

  testWidgets('协议未注册时显示客服且不调用启动程序', (tester) async {
    final original = ZhidieAddons.state.value;
    addTearDown(() => ZhidieAddons.state.value = original);
    ZhidieAddons.state.value = const ZhidieAddonState(wechat: 'zhidie-test');
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: ZhidieAgentLink(
      devices: const [('11', '云电脑一')],
      protocolRegistered: () => false,
      openAgent: (uri) async => throw StateError('unexpected launch'),
    ))));
    expect(find.text('知迭智能体即将推出，届时开通用户可在这里下载'), findsOneWidget);
    expect(find.text('联系知迭客服'), findsOneWidget);
    expect(find.text('打开知迭智能体'), findsNothing);
  });

  test('更新弹窗显示以构建号为补丁位的版本号和第 N 版', () {
    expect(zhidieUpdateOfferTitle('1.5.40', '40'), '发现新版本 v1.5.40（第 40 版）');
    expect(zhidieUpdateVersionLabel('1.5.39', '39'), 'v1.5.39（第 39 版）');
  });
}

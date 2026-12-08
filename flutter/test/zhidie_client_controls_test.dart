import 'package:flutter/material.dart';
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/zhidie/zhidie_privacy.dart';
import 'package:flutter_hbb/zhidie/zhidie_update.dart';
import 'package:flutter_test/flutter_test.dart';

class _Binding extends Fake implements RustdeskImpl {
  String status = '{"on":false}';
  String tokens = '[]';

  @override
  String mainZhidieBridgeStatus({dynamic hint}) => status;

  @override
  String mainZhidieBridgeTokens({dynamic hint}) => tokens;
}

void main() {
  testWidgets('关闭按钮随会话和有效令牌的状态出现或消失', (tester) async {
    final binding = _Binding();
    platformFFI.setBindingForTesting(binding);
    const interval = Duration(milliseconds: 1500);
    await tester.pumpWidget(MaterialApp(
      home: Scaffold(
        body: ZhidieStopAllBridgesButton(interval: interval, onPressed: () {}),
      ),
    ));
    final button = find.text('关闭全部本机桥');
    expect(button, findsNothing);

    binding.status = '{"on":true,"ready":false}';
    await tester.pump(interval);
    expect(button, findsOneWidget);

    binding.status = '{"on":false}';
    binding.tokens = '[{"state":"active","listening":false}]';
    await tester.pump(interval);
    expect(button, findsOneWidget);

    binding.tokens = '[{"state":"revoked"},{"state":"expired"}]';
    await tester.pump(interval);
    expect(button, findsNothing);

    binding.tokens = '{"error":"无法读取令牌记录"}';
    await tester.pump(interval);
    expect(button, findsOneWidget);

    await tester.pumpWidget(const SizedBox.shrink());
  });

  test('更新弹窗显示以构建号为补丁位的版本号和第 N 版', () {
    expect(zhidieUpdateOfferTitle('1.5.40', '40'), '发现新版本 v1.5.40（第 40 版）');
    expect(zhidieUpdateVersionLabel('1.5.39', '39'), 'v1.5.39（第 39 版）');
  });
}

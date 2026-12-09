import 'package:flutter/material.dart';
import 'package:flutter_hbb/zhidie/zhidie_privacy.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  // The user decided this page deals with keys only: it never clears logins,
  // and the 「到源头撤销」 card with outside links was removed.
  testWidgets('only keys are listed, with no revoke-at-the-source card',
      (tester) async {
    tester.view.physicalSize = const Size(1400, 4000);
    addTearDown(tester.view.reset);
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: SingleChildScrollView(
        child: ZhidiePrivacyView(
      devices: const [('1', 'win3')], deviceId: '1', onDevice: (_) {},
      onScan: () {}, scannedAt: DateTime(2026, 12, 6),
      credentials: const [
        ZhidieCredentialItem('ssh_keys', 'SSH 私钥', '2 个私钥', present: true),
        ZhidieCredentialItem('codex', 'Codex 登录', '已登录', present: true),
        ZhidieCredentialItem('browser_edge', 'Edge 浏览器保存的登录', '', present: true),
      ],
      onClearAll: () {}, onClear: (_) {},
      supportVisits: const [])))));
    expect(find.text('SSH 私钥'), findsOneWidget);
    expect(find.text('Codex 登录'), findsNothing,
        reason: 'logins are not cleared here; keep the list to kZhidieKeyItems');
    expect(find.text('Edge 浏览器保存的登录'), findsNothing);
    expect(find.text('全部清除（1 项密钥）'), findsOneWidget);
    expect(find.textContaining('退出'), findsNothing);
    expect(find.text('到源头撤销'), findsNothing);
    await tester.pumpWidget(const SizedBox.shrink());
  });
}

import 'package:flutter/material.dart';
import 'package:flutter_hbb/zhidie/zhidie_privacy.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('a token read from the bridge shows its fingerprint and, once disconnected, '
      'that it still works', () {
    final t = ZhidieBridgeToken.fromJson({
      'peer_id': '123', 'state': 'active', 'fingerprint': '7f3ac2d9',
      'created_ms': DateTime(2026, 12, 6, 15, 2).millisecondsSinceEpoch,
      'expires_ms': DateTime(2026, 12, 7, 15, 2).millisecondsSinceEpoch,
      'last_used_ms': 0, 'last_action': '', 'cleanup_pending': false,
      'listening': false,
    });
    expect(t.shortFingerprint, '7F3A C2D9');
    expect(t.lastUsed, isNull);
    expect(t.disconnectedNote, '已断开，令牌仍有效至 12-07 15:02；要让它彻底失效请点「立即作废」');
  });

  // The user decided this page deals with keys only: it never clears logins and
  // never links to signing out of devices or ending sessions.
  testWidgets('only keys are listed, and revoking at the source offers no sign-out',
      (tester) async {
    final opened = <String>[];
    tester.view.physicalSize = const Size(1400, 4000);
    addTearDown(tester.view.reset);
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: SingleChildScrollView(
        child: ZhidiePrivacyView(
      devices: const [('1', 'win3')], deviceId: '1', onDevice: (_) {},
      token: const ZhidieBridgeToken(), onManageToken: () {},
      onCloseAllBridges: () {}, onScan: () {}, scannedAt: DateTime(2026, 12, 6),
      credentials: const [
        ZhidieCredentialItem('ssh_keys', 'SSH 私钥', '2 个私钥', present: true),
        ZhidieCredentialItem('codex', 'Codex 登录', '已登录', present: true),
        ZhidieCredentialItem('browser_edge', 'Edge 浏览器保存的登录', '', present: true),
      ],
      onClearAll: () {}, onClear: (_) {}, onOpenUrl: opened.add,
      supportVisits: const [])))));
    expect(find.text('SSH 私钥'), findsOneWidget);
    expect(find.text('Codex 登录'), findsNothing,
        reason: 'logins are not cleared here; keep the list to kZhidieKeyItems');
    expect(find.text('Edge 浏览器保存的登录'), findsNothing);
    expect(find.text('全部清除（1 项密钥）'), findsOneWidget);
    expect(find.textContaining('退出'), findsNothing);
    for (final b in tester.widgetList<TextButton>(
        find.byWidgetPredicate((w) => w is TextButton))) {
      b.onPressed?.call();
    }
    expect(opened, isNotEmpty);
    for (final url in opened) {
      expect(url, isNot(matches(r'session|device-activity|account$|Security')),
          reason: '$url looks like a sign-out page; link the key or permission page instead');
    }
    await tester.pumpWidget(const SizedBox.shrink());
  });
}

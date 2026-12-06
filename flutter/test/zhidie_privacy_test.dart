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

  // The user decided the page only links to key and permission pages, never to
  // signing out of devices or ending sessions.
  testWidgets('revoking at the source offers no sign-out', (tester) async {
    final opened = <String>[];
    tester.view.physicalSize = const Size(1400, 4000);
    addTearDown(tester.view.reset);
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: SingleChildScrollView(
        child: ZhidiePrivacyView(
      devices: const [('1', 'win3')], deviceId: '1', onDevice: (_) {},
      token: const ZhidieBridgeToken(), onManageToken: () {},
      onCloseAllBridges: () {}, credentials: const [], onScan: () {},
      onClearAll: () {}, onClear: (_) {}, onOpenUrl: opened.add,
      supportVisits: const [])))));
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
  });
}

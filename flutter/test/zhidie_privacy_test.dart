import 'package:flutter/material.dart';
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/zhidie/zhidie_privacy.dart';
import 'package:flutter_hbb/zhidie/zhidie_privacy_panel.dart';
import 'package:flutter_hbb/zhidie/zhidie_staff_cleanup.dart';
import 'package:flutter_test/flutter_test.dart';

class _PrivacyBinding extends Fake implements RustdeskImpl {
  final visits = <String>[];
  final clears = <(String, String)>[];

  @override
  Future<String> mainZhidiePrivacyLog({required String id, dynamic hint}) async {
    visits.add(id);
    return visits.length == 1 ? '{"error":"offline"}' : '{"entries":[]}';
  }

  @override
  String mainZhidiePrivacyScan({required String id, dynamic hint}) => '';

  @override
  String mainZhidiePrivacyResult({required String id, dynamic hint}) =>
      '{"state":"done","items":[{"key":"ssh_keys","label":"SSH 私钥","detail":"1 项","present":true}]}';

  @override
  String mainZhidiePrivacyClear({required String id, required String keysJson, dynamic hint}) {
    clears.add((id, keysJson));
    return '';
  }
}

void main() {
  for (final removed in [false, true]) {
    testWidgets(removed ? 'removing a device during confirmation cancels the clear'
        : 'visit retry and scan keep the original device after reordering', (tester) async {
      final binding = _PrivacyBinding();
      platformFFI.setBindingForTesting(binding);
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = const Size(1000, 1200);
      addTearDown(tester.view.reset);
      const a = ('1', '电脑甲'), b = ('2', '电脑乙');
      Future<void> showDevices(List<(String, String)> devices) =>
          tester.pumpWidget(MaterialApp(home: Scaffold(body: SingleChildScrollView(
              child: ZhidiePrivacyPanel(devices: devices)))));

      await showDevices([a, b]);
      await tester.pumpAndSettle();
      await tester.tap(find.text('扫描').first);
      if (!removed) await showDevices([b, a]);
      await tester.pump(const Duration(seconds: 1));
      if (!removed) {
        await tester.tap(find.text('重新加载'));
        await tester.pumpAndSettle();
        expect(find.text('本次租期内客服没有连过这台云电脑。'), findsOneWidget);
        expect(binding.visits, ['1', '1']);
      }
      await tester.tap(find.text('清除'));
      await tester.pumpAndSettle();
      expect(find.text('清除「电脑甲」上的密钥？'), findsOneWidget);
      expect(binding.clears, isEmpty);
      if (removed) await showDevices([b]);
      await tester.tap(find.text('确认清除'));
      await tester.pumpAndSettle();
      expect(binding.clears, removed ? isEmpty : equals([('1', '["ssh_keys"]')]));
      await tester.pumpWidget(const SizedBox.shrink());
    });
  }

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

  // With many cloud PCs the names used to be drawn on top of each other.
  testWidgets('many long device names do not overlap', (tester) async {
    tester.view.physicalSize = const Size(1400, 3000);
    addTearDown(tester.view.reset);
    final devices = [for (var i = 1; i <= 9; i++) ('$i', '新加坡-$i · win$i')];
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: SingleChildScrollView(
        child: ZhidiePrivacyView(
      devices: devices, deviceId: '1', onDevice: (_) {},
      onScan: () {}, credentials: const [],
      onClearAll: () {}, onClear: (_) {}, supportVisits: const [])))));
    final rects = [for (final (_, name) in devices) tester.getRect(find.text(name))];
    for (var i = 0; i < rects.length; i++) {
      expect(rects[i].right, lessThanOrEqualTo(1400));
      for (var j = i + 1; j < rects.length; j++) {
        expect(rects[i].overlaps(rects[j]), isFalse,
            reason: '${devices[i].$2} overlaps ${devices[j].$2}');
      }
    }
    await tester.pumpWidget(const SizedBox.shrink());
  });

  // The platform refuses staff scans and clears from 密钥与隐私, so staff get a
  // way to connect and clean up in the cloud PC's own host app instead.
  testWidgets('staff get a connect entry, not scan or clear buttons',
      (tester) async {
    final connected = <String>[];
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: ZhidieStaffCleanupList(
      devices: const [('1', '新加坡-1 · win1'), ('2', '新加坡-2 · win2'), ('3', '已到期设备')],
      expiredIds: const {'3'},
      onConnect: connected.add,
    ))));
    expect(find.text('已到期，无法连接'), findsOneWidget);
    expect(find.widgetWithText(OutlinedButton, '连接'), findsNWidgets(2));
    expect(find.byWidgetPredicate((w) => w is ButtonStyleButton &&
        w.child is Text && RegExp('扫描|清除|清理').hasMatch((w.child as Text).data!)),
        findsNothing);
    await tester.tap(find.widgetWithText(OutlinedButton, '连接').last);
    expect(connected, ['2']);
  });
}

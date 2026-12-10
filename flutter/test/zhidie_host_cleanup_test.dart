import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/zhidie/zhidie_host_cleanup.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  for (final (result, shown) in [
    ('{"state":"failed","items":[],"done":[],"error":"请先登录云电脑桌面后再操作"}',
     '扫描失败：请先登录云电脑桌面后再操作'),
    ('{"state":"failed","items":[],"done":[]}', '扫描失败，请重试'),
    ('{"state":"failed","items":[],"done":[],"error":"  "}', '扫描失败，请重试'),
  ]) {
    testWidgets('a failed scan shows the reason the cloud PC gave: $shown', (tester) async {
      await tester.pumpWidget(MaterialApp(home: Scaffold(body: ZhidieHostCleanupPage(
          api: ZhidieHostCleanupApi(scan: () => '', run: (_) => '', result: () => result)))));
      await tester.tap(find.text('扫描'));
      await tester.pump(const Duration(seconds: 1));
      await tester.pump();
      expect(find.text(shown), findsOneWidget);
    });
  }


  testWidgets('全选 skips unavailable entries and includes confirmed legacy logins', (tester) async {
    tester.view.physicalSize = const Size(1600, 2400);
    tester.view.devicePixelRatio = 2;
    addTearDown(tester.view.reset);
    List<String>? ran;
    final result = jsonEncode({
      'state': 'done',
      'items': [
        {'key': 'downloads', 'label': '下载', 'count': 3, 'bytes': 2048},
        {'key': 'documents', 'label': '文档', 'count': 9, 'bytes': 9, 'skipped': true,
         'note': '已重定向到 OneDrive，会跳过'},
        {'key': 'music', 'label': '音乐', 'count': 0, 'bytes': 0},
        {'key': 'ssh_keys', 'label': 'SSH 私钥', 'count': 2, 'bytes': 10},
        {'key': 't3_connect', 'label': '旧版智能体本机登录', 'count': 1},
      ],
      'done': [],
    });
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: ZhidieHostCleanupPage(
        api: ZhidieHostCleanupApi(scan: () => '', run: (keys) {
          ran = keys;
          return '';
        }, result: () => result)))));
    await tester.tap(find.text('扫描'));
    await tester.pump(const Duration(seconds: 1));
    await tester.pump();
    expect(find.text('先勾选要清理的类别'), findsOneWidget,
        reason: 'nothing is ticked by default');
    expect(find.text('旧版智能体数据和密钥'), findsOneWidget);
    expect(find.text('旧版智能体本机登录'), findsOneWidget);

    await tester.tap(find.text('全选'));
    await tester.pump();
    expect(find.text('取消全选'), findsOneWidget);
    await tester.tap(find.textContaining('清理所选（3 类'));
    await tester.pumpAndSettle();
    expect(ran, isNull);
    expect(find.text('将清除旧版智能体的本机登录。其他软件的登录、软件设置和同步盘里的文件夹会保留。'), findsOneWidget);
    await tester.tap(find.text('永久删除'));
    await tester.pump();
    expect(ran, ['downloads', 'ssh_keys', 't3_connect']);
    await tester.pump(const Duration(seconds: 1));
  });
}

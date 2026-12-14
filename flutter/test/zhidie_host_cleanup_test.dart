import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/zhidie/zhidie_host_cleanup.dart';
import 'package:flutter_test/flutter_test.dart';

import 'zhidie_ui_channels_test.dart' show setUpZhidieClientBinding;

void main() {
  setUpAll(setUpZhidieClientBinding);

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


  testWidgets('host 全选 includes SSH keys and skips unavailable entries', (tester) async {
    tester.view.physicalSize = const Size(1600, 2400);
    tester.view.devicePixelRatio = 2;
    addTearDown(tester.view.reset);
    final runs = <List<String>>[];
    final result = jsonEncode({
      'state': 'done',
      'items': [
        {'key': 'downloads', 'label': '下载', 'count': 3, 'bytes': 2048},
        {'key': 'documents', 'label': '文档', 'count': 9, 'bytes': 9, 'skipped': true,
         'note': '已重定向到 OneDrive，会跳过'},
        {'key': 'bridge', 'label': '本机桥配置和令牌', 'count': 0, 'bytes': 0},
        {'key': 't3_data', 'label': '旧版智能体项目和使用数据', 'count': 2, 'bytes': 10},
        {'key': 'ssh_keys', 'label': 'SSH 私钥', 'count': 2, 'bytes': 10},
      ],
      'done': [],
    });
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: ZhidieHostCleanupPage(
        api: ZhidieHostCleanupApi(scan: () => '', run: (keys) {
          runs.add(keys);
          return '';
        }, result: () => runs.isEmpty ? result :
            '{"state":"done","done":[{"key":"downloads","removed":3}]}')))));
    expect(find.textContaining('可单独清除 SSH 私钥，各软件的登录都保留'), findsOneWidget);
    expect(find.textContaining('读取文件内容、计算摘要'), findsOneWidget);
    await tester.tap(find.text('扫描'));
    await tester.pump(const Duration(seconds: 1));
    await tester.pump();
    expect(find.text('先勾选要清理的类别'), findsOneWidget,
        reason: 'nothing is ticked by default');
    expect(find.text('旧版智能体数据和本机桥项目文件'), findsOneWidget);
    expect(find.text('本机桥项目文件'), findsOneWidget);
    expect(find.textContaining('报告未删除的数量'), findsOneWidget);
    expect(find.text('密钥'), findsOneWidget);
    expect(find.text('SSH 私钥'), findsOneWidget);

    await tester.tap(find.text('全选'));
    await tester.pump();
    expect(find.text('取消全选'), findsOneWidget);
    await tester.tap(find.textContaining('清理所选（3 类'));
    await tester.pumpAndSettle();
    expect(find.textContaining('SSH 私钥删除后无法恢复；扫描后如有变化需重新扫描'), findsOneWidget);
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    expect(runs, isEmpty);
    await tester.tap(find.textContaining('清理所选（3 类'));
    await tester.pumpAndSettle();
    tester.view.physicalSize = const Size(1600, 600);
    await tester.pumpAndSettle();
    final warning = find.text('各账号登录和软件设置不会删。'
        '清理个人文件时会跳过路径含 OneDrive 的目录和目录链接，其他同步目录中的文件可能被删除。');
    await tester.ensureVisible(warning);
    await tester.pumpAndSettle();
    expect(tester.getBottomLeft(warning).dy, lessThan(tester.getTopLeft(find.text('永久删除')).dy));
    await tester.tap(find.text('永久删除'));
    await tester.pump();
    tester.view.physicalSize = const Size(1600, 2400);
    await tester.pump(const Duration(seconds: 1));
    await tester.pumpAndSettle();
    expect(find.text('已删 3 项'), findsOneWidget);
    expect(find.text('如需继续清理，请重新扫描。'), findsOneWidget);
    await tester.tap(find.byType(Checkbox).first);
    await tester.pump();
    expect(find.textContaining('清理所选'), findsNothing);
    expect(find.text('全选'), findsNothing);
    expect(runs, [['downloads', 't3_data', 'ssh_keys']]);
  });

  testWidgets('customer 全选 excludes SSH keys even if returned by the scan', (tester) async {
    final runs = <List<String>>[];
    const result = '{"state":"done","items":[{"key":"downloads","label":"下载","count":1},'
        '{"key":"ssh_keys","label":"SSH 私钥","count":1}]}';
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: ZhidieHostCleanupPage(
        deviceName: '电脑甲',
        api: ZhidieHostCleanupApi(scan: () => '', run: (keys) {
          runs.add(keys);
          return '';
        }, result: () => result)))));
    expect(find.textContaining('各软件的登录和密钥都保留'), findsOneWidget);
    await tester.tap(find.text('扫描'));
    await tester.pump(const Duration(seconds: 1));
    await tester.pump();
    expect(find.text('SSH 私钥'), findsNothing);
    await tester.tap(find.text('全选'));
    await tester.pump();
    await tester.tap(find.textContaining('清理所选（1 类'));
    await tester.pumpAndSettle();
    expect(find.textContaining('SSH 私钥'), findsNothing);
    await tester.tap(find.text('永久删除'));
    await tester.pump();
    await tester.pump(const Duration(seconds: 1));
    await tester.pumpAndSettle();
    expect(runs, [['downloads']]);
  });
}

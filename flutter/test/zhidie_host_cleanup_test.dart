import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/zhidie/zhidie_host_cleanup.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  // The host window's 清除用户数据 is for support staff and for the customer at
  // the cloud PC: nothing is ticked until someone picks, 全选 gives support a
  // one-click choice, and only T3 Connect is signed out.
  testWidgets('全选 picks what can be cleaned and keeps other logins', (tester) async {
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
        {'key': 't3_connect', 'label': 'T3 Code 官方登录（T3 Connect）', 'count': 1},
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

    await tester.tap(find.text('全选'));
    await tester.pump();
    expect(find.text('取消全选'), findsOneWidget);
    await tester.tap(find.textContaining('清理所选（2 类'));
    await tester.pumpAndSettle();
    expect(find.text('将退出 T3 Code 官方登录。'), findsOneWidget);
    expect(find.text('其他账号登录、软件设置和同步盘里的文件夹不会删。'), findsOneWidget);
    await tester.tap(find.text('永久删除'));
    await tester.pump();
    expect(ran, ['downloads', 't3_connect']);
    await tester.pump(const Duration(seconds: 1));
  });
}

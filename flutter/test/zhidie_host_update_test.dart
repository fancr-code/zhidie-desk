import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/zhidie/zhidie_host_update.dart';
import 'package:flutter_test/flutter_test.dart';

String _status(String state, {String error = ''}) => jsonEncode({
      'state': state,
      'current_version': '1.5.42',
      'current_build': 42,
      'version': '1.5.43',
      'build': 43,
      'confirmation': '7303b1eb935448038b366468da19ef31',
      'error': error,
    });

Future<void> _show(
    WidgetTester tester, Future<String> Function(String) request) async {
  await tester.pumpWidget(MaterialApp(
    home: Scaffold(body: ZhidieHostUpdateSettings(request: request)),
  ));
  await tester.pump();
}

void main() {
  testWidgets('检查期间禁止重复点击，展示最新版本及构建号', (tester) async {
    final check = Completer<String>();
    var status = _status('idle');
    var checks = 0;
    await _show(tester, (action) async {
      if (action == 'status') return status;
      checks++;
      return check.future;
    });
    await tester.tap(find.text('检查更新'));
    await tester.pump();
    expect(tester.widget<OutlinedButton>(find.byType(OutlinedButton)).onPressed,
        isNull);
    status = _status('latest');
    check.complete('');
    await tester.pumpAndSettle();
    expect(checks, 1);
    expect(find.text('已是最新版本（1.5.42，构建 42）'), findsOneWidget);
  });

  testWidgets('新版须确认后安装，更新期间禁止再次检查', (tester) async {
    var status = _status('idle');
    var installs = 0;
    await _show(tester, (action) async {
      if (action == 'status') return status;
      if (action == 'check') {
        status = _status('available');
      } else {
        expect(action, 'install:7303b1eb935448038b366468da19ef31');
        installs++;
        status = _status('updating');
      }
      return '';
    });
    await tester.tap(find.text('检查更新'));
    await tester.pumpAndSettle();
    expect(find.text('当前版本 1.5.42，构建 42'), findsOneWidget);
    expect(find.text('新版本 1.5.43，构建 43'), findsOneWidget);
    await tester.tap(find.text('立即更新'));
    await tester.pumpAndSettle();
    expect(find.textContaining('更新期间远程连接会断开'), findsOneWidget);
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    expect(installs, 0);
    await tester.tap(find.text('立即更新'));
    await tester.pumpAndSettle();
    await tester.tap(find.descendant(
        of: find.byType(AlertDialog), matching: find.text('立即更新')));
    await tester.pumpAndSettle();
    expect(installs, 1);
    expect(find.text('正在更新，请稍候'), findsOneWidget);
    expect(tester.widget<OutlinedButton>(find.byType(OutlinedButton)).onPressed,
        isNull);
    expect(find.text('立即更新'), findsNothing);
  });

  testWidgets('原样展示检查、签名和下载失败的提示', (tester) async {
    var status = _status('idle');
    await _show(tester, (_) async => status);
    for (final error in [
      '检查更新失败，请稍后重试',
      '更新签名校验不通过，已拒绝更新',
      '下载更新失败或安装包校验不通过，请稍后重试',
    ]) {
      status = _status('failed', error: error);
      await tester.pump(const Duration(seconds: 2));
      await tester.pump();
      expect(find.text(error), findsOneWidget);
      expect(find.text('立即更新'), findsNothing);
    }
  });
}

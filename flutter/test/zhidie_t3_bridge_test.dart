import 'package:flutter/material.dart';
import 'package:flutter_hbb/zhidie/zhidie_t3_bridge.dart';
import 'package:flutter_hbb/zhidie/zhidie_t3_ssh.dart';
import 'package:flutter_test/flutter_test.dart';

Future<ZhidieBridgeGrant?> _openAuthorize(WidgetTester tester,
    {required String Function(String) checkFolder}) async {
  ZhidieBridgeGrant? grant;
  await tester.pumpWidget(MaterialApp(home: Builder(builder: (context) =>
      TextButton(
        onPressed: () async => grant = await showDialog<ZhidieBridgeGrant>(
            context: context,
            builder: (_) => ZhidieBridgeAuthorizeDialog(
                deviceName: 'win3',
                pickFolder: () async => r'D:\work\site',
                checkFolder: checkFolder)),
        child: const Text('open')))));
  await tester.tap(find.text('open'));
  await tester.pumpAndSettle();
  return grant;
}

FilledButton _confirm(WidgetTester tester) => tester.widget<FilledButton>(
    find.widgetWithText(FilledButton, '确认授权本机'));

void main() {
  testWidgets('authorizing needs a folder and an access level, then returns the grant',
      (tester) async {
    ZhidieBridgeGrant? grant;
    await tester.pumpWidget(MaterialApp(home: Builder(builder: (context) =>
        TextButton(
          onPressed: () async => grant = await showDialog<ZhidieBridgeGrant>(
              context: context,
              builder: (_) => ZhidieBridgeAuthorizeDialog(
                  deviceName: 'win3',
                  pickFolder: () async => r'D:\work\site',
                  checkFolder: (path) => '{"path": "D:\\\\work\\\\site"}')),
          child: const Text('open')))));
    await tester.tap(find.text('open'));
    await tester.pumpAndSettle();
    expect(_confirm(tester).onPressed, isNull);

    await tester.tap(find.text('选择文件夹'));
    await tester.pumpAndSettle();
    expect(find.text(r'D:\work\site'), findsOneWidget);
    expect(_confirm(tester).onPressed, isNull);

    await tester.tap(find.text('只读'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('确认授权本机'));
    await tester.pumpAndSettle();
    expect(grant?.toJson(),
        '{"folders":["D:\\\\work\\\\site"],"write":false,"minutes":60}');
  });

  testWidgets('a refused folder shows the reason and is not added', (tester) async {
    await _openAuthorize(tester,
        checkFolder: (_) => '{"error": "不能选择整个磁盘"}');
    await tester.tap(find.text('选择文件夹'));
    await tester.pumpAndSettle();
    expect(find.text('不能选择整个磁盘'), findsOneWidget);
    expect(find.text(r'D:\work\site'), findsNothing);
  });

  testWidgets('adding an SSH server sends name, address, port and user', (tester) async {
    final sent = <Map<String, Object>>[];
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: ZhidieSshAddForm(
        enabled: true, onAdd: (target) { sent.add(target); return ''; }))));
    FilledButton add() => tester.widget<FilledButton>(find.byType(FilledButton));
    expect(add().onPressed, isNull);

    final fields = find.byType(TextField);
    await tester.enterText(fields.at(0), '官网');
    await tester.enterText(fields.at(1), ' 203.0.113.10 ');
    await tester.enterText(fields.at(2), '2222');
    await tester.enterText(fields.at(3), 'root');
    await tester.pump();
    await tester.tap(find.text('添加'));
    await tester.pump();
    expect(sent, [{'name': '官网', 'host': '203.0.113.10', 'port': 2222, 'user': 'root'}]);
    expect(tester.widget<TextField>(fields.at(0)).controller!.text, isEmpty);
  });

  test('status shows the time left, or that it lasts until disconnect', () {
    expect(ZhidieBridgeStatus.fromJson({'on': true, 'remaining_secs': 2860})
        .remainingText, '剩余 48 分钟');
    expect(ZhidieBridgeStatus.fromJson({'on': true, 'remaining_secs': null})
        .remainingText, '直到断开云电脑');
  });
}

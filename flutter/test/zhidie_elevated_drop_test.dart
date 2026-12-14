import 'package:flutter/material.dart';
import 'package:flutter_hbb/models/file_model.dart';
import 'package:flutter_hbb/models/model.dart' show FFI;
import 'package:flutter_hbb/zhidie/zhidie_drop_upload.dart';
import 'package:flutter_hbb/zhidie/zhidie_elevated_drop.dart';
import 'package:flutter_hbb/zhidie/zhidie_file_transfer_style.dart';
import 'package:flutter_test/flutter_test.dart';

import 'zhidie_ui_channels_test.dart' show setUpZhidieClientBinding;

bool? answer;

class _Session extends Fake implements FFI {}

Future<void> _ask(WidgetTester tester) async {
  answer = null;
  await tester.pumpWidget(MaterialApp(home: Builder(builder: (context) =>
      TextButton(
        onPressed: () async => answer = await zhidieConfirmElevatedDrop(context,
            paths: [r'C:\Users\a\Desktop\report.docx', r'D:\work\site'],
            peerId: '123456789', peerName: 'win3'),
        child: const Text('drop')))));
  await tester.tap(find.text('drop'));
  await tester.pumpAndSettle();
}

void main() {
  setUpAll(setUpZhidieClientBinding);

  test('Retina 松手坐标已是逻辑点，Windows 仍按像素比换算', () {
    const point = Offset(360, 240);
    expect(zhidieUploadPoint(point, 2, macOS: true), point);
    expect(zhidieUploadPoint(point, 2, macOS: false), const Offset(180, 120));
  });

  test('上传空目录按本机解析相对路径，按对端拼接目标', () {
    const root = '/Users/小林/资料';
    String target(String directory, bool windows) => zhidieUploadDirectory(
        root, directory, windows ? r'D:\资料' : '/home/资料',
        posixLocal: true, windowsPeer: windows);
    expect(target(root, true), r'D:\资料');
    expect(target('$root/报告/空 目录', true), r'D:\资料\报告\空 目录');
    expect(target('$root/报告/空 目录', false), '/home/资料/报告/空 目录');
    expect(zhidieUploadDirectory(r'C:\src', r'C:\src\a\b', '/tmp/src',
        posixLocal: false, windowsPeer: false), '/tmp/src/a/b');
  });

  test('全部取消上传不显示成功，失败提示不包含传输层原文', () {
    expect(zhidieUploadResult('已传到对方电脑', 0), '已取消');
    expect(zhidieUploadResult('已传到对方电脑', 1), '已传到对方电脑 · 1 项');
    expect(zhidieUploadError('Permission denied (os error 5)'), '没有文件传输权限，请确认权限后重试');
    expect(zhidieUploadError('unknown private details'), '上传失败，请检查连接后重新拖放文件');
  });

  testWidgets('传输队列有任务时可折叠，后续任务不会强制展开', (tester) async {
    final model = FileModel(WeakReference<FFI>(_Session()));
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: ZhidieFileTransferBody(
      model: model, local: const SizedBox(), remote: const SizedBox(),
      jobs: const Text('任务详情'),
    ))));
    model.jobController.jobTable.add(JobProgress());
    await tester.pump();
    expect(find.text('任务详情'), findsOneWidget);
    await tester.tap(find.text('传输队列：1 项任务'));
    await tester.pump();
    model.jobController.jobTable.add(JobProgress());
    await tester.pump();
    expect(find.text('任务详情'), findsNothing);
    await tester.tap(find.text('传输队列：2 项任务'));
    await tester.pump();
    expect(find.text('任务详情'), findsOneWidget);
  });

  // While 知迭 runs elevated any local process can post a drop to it, so an
  // upload starts only after the user confirms.
  testWidgets('an elevated drop does not upload unless the user confirms',
      (tester) async {
    await _ask(tester);
    expect(find.textContaining('「win3」（ID 123456789）'), findsOneWidget);
    expect(find.textContaining(r'C:\Users\a\Desktop\report.docx'), findsOneWidget);
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    expect(answer, isFalse);
  });

  testWidgets('dismissing the confirmation does not upload either', (tester) async {
    await _ask(tester);
    await tester.tapAt(const Offset(5, 5));
    await tester.pumpAndSettle();
    expect(answer, isFalse);
  });

  testWidgets('confirming uploads', (tester) async {
    await _ask(tester);
    await tester.tap(find.text('上传'));
    await tester.pumpAndSettle();
    expect(answer, isTrue);
  });

  test('only absolute local or UNC paths are kept', () {
    expect(zhidieAbsolutePaths([r'C:\a.txt', 'relative.txt', r'..\x', r'\\srv\share\f',
        'D:/b', 'C:', r'\\srv', r'\one', r'\\?\C:\x', r'\\.\PhysicalDrive0\x',
        r'\\?\UNC\srv\share']), [r'C:\a.txt', r'\\srv\share\f', 'D:/b']);
  });

  // A drop on the remote pane copies from the cloud PC into the local folder.
  testWidgets('a drop on the remote pane asks to download, not upload', (tester) async {
    answer = null;
    await tester.pumpWidget(MaterialApp(home: Builder(builder: (context) =>
        TextButton(
          onPressed: () async => answer = await zhidieConfirmElevatedDrop(context,
              paths: [r'C:\Users\a\Desktop\report.docx'], peerId: '1',
              peerName: 'win3', downloadTo: r'D:\in'),
          child: const Text('drop')))));
    await tester.tap(find.text('drop'));
    await tester.pumpAndSettle();
    expect(find.textContaining(r'D:\in'), findsOneWidget);
    expect(find.text('上传'), findsNothing);
    await tester.tap(find.text('下载'));
    await tester.pumpAndSettle();
    expect(answer, isTrue);
  });
}

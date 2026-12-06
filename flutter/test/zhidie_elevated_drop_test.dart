import 'package:flutter/material.dart';
import 'package:flutter_hbb/zhidie/zhidie_elevated_drop.dart';
import 'package:flutter_test/flutter_test.dart';

bool? answer;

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

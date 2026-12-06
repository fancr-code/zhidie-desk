import 'package:flutter/material.dart';
import 'package:flutter_hbb/zhidie/zhidie_t3.dart';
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
        '{"folders":["D:\\\\work\\\\site"],"write":false,"minutes":60,"token_ttl":"1d"}');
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

  test('opening T3 Code never fails silently', () {
    for (final error in ['', '无法打开配对链接', '请先安装 T3 Code 桌面版', '配对链接已过期，请重新配对']) {
      expect(zhidieT3OpenError(error), isNotEmpty);
    }
    expect(zhidieT3OpenError('无法打开配对链接'), contains('用浏览器打开'));
  });

  testWidgets('this PC connects with one button; the QR for other devices stays folded',
      (tester) async {
    var connects = 0;
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: Column(children: [
      ZhidieT3ConnectView(paired: false, onConnect: () => connects++, onBrowser: () {}),
      ZhidieT3OthersView(expanded: false, onToggle: () {},
          url: 'http://100.88.1.2:3773/pair#secret', live: true),
    ]))));
    await tester.tap(find.text('一键连接本机 T3 Code'));
    expect(connects, 1);
    expect(find.text('不装软件，用浏览器打开'), findsOneWidget);
    expect(find.text('其他设备连接（扫码）'), findsOneWidget);
    expect(find.textContaining('pair#secret'), findsNothing);
    expect(find.text('复制链接'), findsNothing);

    await tester.pumpWidget(MaterialApp(home: Scaffold(body: ZhidieT3OthersView(
        expanded: true, onToggle: () {}, url: 'http://100.88.1.2:3773/pair#secret',
        live: true, onCopy: () {}, onNew: () {}))));
    expect(find.text('复制链接'), findsOneWidget);
    expect(find.text('生成新的配对码'), findsOneWidget);
    expect(find.textContaining('pair#secret'), findsNothing,
        reason: 'the link carries the pairing token; show the QR and a copy button only');
  });

  // While 手机连接 is on, T3 listens on loopback only: this PC connects
  // through T3 Connect and nothing offers LAN pairing.
  testWidgets('with 手机连接 on, the PC is sent to T3 Connect, not LAN pairing',
      (tester) async {
    var opened = 0;
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: Column(children: [
      ZhidieT3ConnectView(paired: true, connectActive: true,
          onConnect: () {}, onOpenApp: () => opened++, onBrowser: () {}),
      ZhidieT3OthersView(expanded: true, onToggle: () {}, connectActive: true,
          phone: const ZhidieT3PhoneView(state: 'connected', active: true),
          url: 'http://100.88.1.2:3773/pair#secret', live: true,
          onCopy: () {}, onNew: () {}),
    ]))));
    expect(find.text('一键连接本机 T3 Code'), findsNothing);
    expect(find.text('重新连接'), findsNothing);
    expect(find.text('不装软件，用浏览器打开'), findsNothing);
    expect(find.text('生成新的配对码'), findsNothing);
    expect(find.text('手机连接 / 其他电脑扫码'), findsOneWidget);
    expect(find.text('手机连接模式'), findsOneWidget);
    expect(find.text('手机连接开启中，局域网直连已暂停。打开本机 T3 Code，登录同一个 T3 账号就能看到这台云电脑。'),
        findsOneWidget);
    expect(find.textContaining('局域网扫码配对已暂停'), findsOneWidget);
    await tester.tap(find.text('打开 T3 Code'));
    expect(opened, 1);
  });

  // Revoking from the authorize dialog asks first; cancelling keeps the token.
  testWidgets('cancelling 立即作废 keeps the existing token', (tester) async {
    tester.view.physicalSize = const Size(1600, 2400);
    tester.view.devicePixelRatio = 2;
    addTearDown(tester.view.reset);
    var asked = 0;
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: Builder(
        builder: (context) => TextButton(
          onPressed: () => showDialog(context: context,
              builder: (_) => ZhidieBridgeAuthorizeDialog(deviceName: 'win3',
                  tokenExpires: DateTime(2026, 12, 7, 15, 2),
                  onRevokeToken: () async {
                    asked++;
                    return null;
                  })),
          child: const Text('open'))))));
    await tester.tap(find.text('open'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('立即作废'));
    await tester.pumpAndSettle();
    expect(asked, 1);
    expect(find.textContaining('已有有效令牌，到期 12-07 15:02'), findsOneWidget);
  });

  // Connect can report an error while T3 is still loopback-only; the way out
  // is turning it off, and a still-linked account can be signed out.
  testWidgets('手机连接 offers the step that gets out of each state', (tester) async {
    var disabled = 0, opened = 0, copied = 0;
    Future<void> show(String state, {bool active = false, bool offline = false,
        bool busy = false}) => tester.pumpWidget(
        MaterialApp(home: Scaffold(body: ZhidieT3PhoneView(state: state,
            active: active, offline: offline, busy: busy, onEnable: () {},
            onDisable: () => disabled++, onRefresh: () {},
            onOpenUrl: () => opened++, onCopyCode: () => copied++))));
    await show('error', active: true);
    expect(find.text('关闭手机连接'), findsOneWidget);
    expect(find.text('开启手机连接'), findsNothing);
    await show('disabled');
    expect(find.text('已关闭（未解绑）'), findsOneWidget);
    expect(find.text('退出并解绑'), findsOneWidget);
    expect(find.textContaining('点「退出并解绑」'), findsOneWidget);
    expect(find.text('开启手机连接'), findsOneWidget);
    await tester.tap(find.text('退出并解绑'));
    expect(disabled, 1);
    await show('waiting', active: true);
    expect(find.text('取消开启'), findsOneWidget);
    expect(find.text('复制验证码'), findsOneWidget);
    expect(find.textContaining('验证码 15 分钟内有效，过期请点「取消开启」后重新开启。'), findsOneWidget);
    await tester.tap(find.text('打开链接'));
    await tester.tap(find.text('复制验证码'));
    await tester.tap(find.text('取消开启'));
    expect(opened, 1);
    expect(copied, 1);
    expect(disabled, 2);
    await show('connected', active: true);
    expect(find.text('已开启'), findsOneWidget);
    expect(find.text('关闭手机连接'), findsOneWidget);
    expect(find.text('云电脑离线，暂时不能开关手机连接。'), findsNothing);
    await show('connected', active: true, offline: true);
    expect(find.text('云电脑离线，暂时不能开关手机连接。'), findsOneWidget);
    await show('waiting', active: true, busy: true);
    expect(find.text('请稍候…'), findsOneWidget);
    expect(tester.widget<OutlinedButton>(find.widgetWithText(OutlinedButton, '请稍候…'))
        .onPressed, isNull);
    await show('unknown');
    expect(find.text('查询状态'), findsOneWidget);
  });
}

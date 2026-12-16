import 'dart:io';
import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart' show ColorThemeExtension, globalKey;
import 'package:flutter_hbb/zhidie/zhidie_addon_intro.dart';
import 'package:flutter_hbb/zhidie/zhidie_contact.dart';
import 'package:flutter_hbb/zhidie/zhidie_platform.dart';
import 'package:flutter_hbb/zhidie/zhidie_ssh.dart';
import 'package:flutter_test/flutter_test.dart';

// ZHIDIE_SHOT_DIR=<folder> also renders the intro pages to PNG with real fonts, to look at them.
final _shotDir = Platform.environment['ZHIDIE_SHOT_DIR'] ?? '';

Future<void> _loadFont(String family, List<String> files) async {
  final loader = FontLoader(family);
  for (final file in files) {
    final bytes = File(file).readAsBytesSync();
    loader.addFont(Future.value(ByteData.view(bytes.buffer)));
  }
  await loader.load();
}

void main() {
  testWidgets('剪贴板写入失败不会提示成功，微信号仍可手动复制', (tester) async {
    final original = ZhidieAddons.state.value;
    addTearDown(() => ZhidieAddons.state.value = original);
    ZhidieAddons.state.value = const ZhidieAddonState(wechat: 'zhidie-kf');
    final messenger = tester.binding.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(SystemChannels.platform, (call) async {
      if (call.method == 'Clipboard.setData') throw PlatformException(code: 'busy');
      return null;
    });
    addTearDown(() => messenger.setMockMethodCallHandler(SystemChannels.platform, null));
    await tester.pumpWidget(MaterialApp(
      navigatorKey: globalKey,
      theme: ThemeData(extensions: [ColorThemeExtension.light]),
      home: const Scaffold(body: ZhidieContactCard(title: '联系客服')),
    ));
    await tester.tap(find.text('复制'));
    await tester.pumpAndSettle();
    expect(find.textContaining('已复制'), findsNothing);
    expect(find.text('复制失败，请选中文字后手动复制'), findsOneWidget);
    expect(tester.widget<SelectableText>(find.byType(SelectableText))
        .textSpan?.toPlainText(), contains('zhidie-kf'));
    await tester.pump(const Duration(seconds: 3));
  });

  test('unknown state shows the original pages; the platform still decides', () {
    expect(const ZhidieAddonState().allows(ZhidieAddon.lan), isTrue);
    expect(const ZhidieAddonState().allows(ZhidieAddon.agent), isTrue);
  });

  test('agent includes the LAN, LAN alone does not include the agent', () {
    const none = ZhidieAddonState(known: true);
    const lan = ZhidieAddonState(known: true, lan: true);
    const agent = ZhidieAddonState(known: true, agent: true);
    const staff = ZhidieAddonState(known: true, staff: true);
    expect(none.allows(ZhidieAddon.lan), isFalse);
    expect(none.allows(ZhidieAddon.agent), isFalse);
    expect(lan.allows(ZhidieAddon.lan), isTrue);
    expect(lan.allows(ZhidieAddon.agent), isFalse);
    expect(agent.allows(ZhidieAddon.lan), isTrue);
    expect(agent.allows(ZhidieAddon.agent), isTrue);
    expect(staff.allows(ZhidieAddon.lan), isTrue);
    expect(staff.allows(ZhidieAddon.agent), isTrue);
    // 服务器直连随虚拟局域网开通，开了智能体也有。
    expect(none.allows(ZhidieAddon.servers), isFalse);
    expect(lan.allows(ZhidieAddon.servers), isTrue);
    expect(agent.allows(ZhidieAddon.servers), isTrue);
  });

  testWidgets('connected servers show the desktop shortcut or its creation failure', (tester) async {
    await tester.pumpWidget(MaterialApp(
      home: Scaffold(body: SingleChildScrollView(child: ZhidieSshServersView(
        servers: [
          ZhidieSshServer.fromJson({
            'alias': 'dev', 'name': '开发', 'status': 'connected',
            'shortcut': '服务器 开发 (2).lnk',
          }),
          ZhidieSshServer.fromJson({
            'alias': 'test', 'name': '测试', 'status': 'connected', 'shortcut': '',
            'message': '已连通，但未能创建桌面快捷方式：找不到当前用户的桌面目录',
          }),
        ],
        open: true, enabled: true, error: '', host: TextEditingController(),
        onToggle: () {}, onAdd: (_) => '',
        onTest: (_) {}, onRemove: (_) {}, onCopy: (_, __) {},
      ))),
    ));
    expect(find.textContaining('连通后，可在云电脑的终端里运行 SSH 命令'), findsOneWidget);
    expect(find.textContaining('云电脑桌面上已放好「服务器 开发 (2)」'), findsOneWidget);
    expect(find.textContaining('删除这台服务器时，桌面上的快捷方式会一起删除'), findsOneWidget);
    expect(find.textContaining('找不到当前用户的桌面目录'), findsOneWidget);
    expect(find.text('ssh zd-dev'), findsOneWidget);
    expect(find.text('ssh zd-test'), findsOneWidget);
  });

  for (final addon in ZhidieAddon.values) {
    for (final width in [900.0, 560.0]) {
      testWidgets('intro ${addon.name} lays out at $width without overflow', (tester) async {
        ZhidieAddons.state.value = const ZhidieAddonState(
            known: true, wechat: 'zhidie-kf', text: '加客服微信，或在客服群里说一声。');
        if (_shotDir.isNotEmpty) {
          await tester.runAsync(() async {
            await _loadFont('ZhTest', ['C:/Windows/Fonts/Deng.ttf', 'C:/Windows/Fonts/Dengb.ttf']);
            final sdk = Platform.environment['FLUTTER_ROOT'] ?? '';
            await _loadFont('MaterialIcons',
                ['$sdk/bin/cache/artifacts/material_fonts/materialicons-regular.otf']);
          });
        }
        tester.view.physicalSize = Size(width, 1400);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);
        final key = GlobalKey();
        await tester.pumpWidget(MaterialApp(
          debugShowCheckedModeBanner: false,
          theme: ThemeData(fontFamily: 'ZhTest'),
          home: Scaffold(
            backgroundColor: const Color(0xFFF3F7F6),
            body: SingleChildScrollView(
              child: RepaintBoundary(
                key: key,
                child: Container(
                  color: const Color(0xFFF3F7F6),
                  padding: const EdgeInsets.symmetric(horizontal: 26, vertical: 22),
                  child: ZhidieAddonIntro(addon: addon),
                ),
              ),
            ),
          ),
        ));
        await tester.pumpAndSettle();
        if (!zhidieAgentSupported) {
          expect(find.textContaining('智能体'), findsNothing);
          if (addon == ZhidieAddon.agent) return;
        }
        expect(find.text('联系客服或客服群开通'), findsOneWidget);
        expect(find.textContaining('zhidie-kf', findRichText: true), findsOneWidget);
        expect(find.text('复制微信号'), findsOneWidget);
        expect(find.text('让智能体去服务器上干活'),
            addon == ZhidieAddon.agent ? findsOneWidget : findsNothing);
        expect(find.text('没有服务器？用知迭计算服务器'),
            addon == ZhidieAddon.servers ? findsOneWidget : findsNothing);
        expect(find.textContaining('可通过知迭自建的中继'),
            addon == ZhidieAddon.lan ? findsOneWidget : findsNothing);
        expect(find.textContaining('如果桌面快捷方式创建成功'),
            addon == ZhidieAddon.servers ? findsOneWidget : findsNothing);
        expect(tester.takeException(), isNull);
        if (_shotDir.isEmpty) return;
        await tester.runAsync(() async {
          for (final element in find.byType(Image).evaluate()) {
            final widget = element.widget as Image;
            await precacheImage(widget.image, element);
          }
        });
        await tester.pumpAndSettle();
        await tester.runAsync(() async {
          final boundary = key.currentContext!.findRenderObject() as RenderRepaintBoundary;
          final image = await boundary.toImage(pixelRatio: 1.5);
          final png = await image.toByteData(format: ui.ImageByteFormat.png);
          File('$_shotDir/addon_${addon.name}_${width.toInt()}.png')
              .writeAsBytesSync(png!.buffer.asUint8List());
        });
      });
    }
  }
}

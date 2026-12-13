import 'dart:convert';
import 'dart:io';
import 'dart:ui' as ui;
import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart'
    show ColorThemeExtension, MyTheme, gFFI, globalKey, initGlobalFFI, isTest;
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/desktop/pages/server_page.dart';
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/models/server_model.dart';
import 'package:flutter_hbb/zhidie/zhidie_connection_widgets.dart';
import 'package:flutter_hbb/zhidie/zhidie_privacy.dart';
import 'package:flutter_hbb/zhidie/zhidie_theme.dart';
import 'package:flutter_hbb/zhidie/zhidie_update.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:provider/provider.dart';

class _CmBinding extends Fake implements RustdeskImpl {
  bool readOnly = false;
  final changes = <(int, String, bool)>[];

  @override
  bool isIncomingOnly({dynamic hint}) => false;
  @override
  bool isOutgoingOnly({dynamic hint}) => false;
  @override
  bool isDisableAb({dynamic hint}) => true;
  @override
  bool isDisableGroupPanel({dynamic hint}) => true;
  @override
  String getLocalFlutterOption({required String k, dynamic hint}) => '';
  @override
  String mainGetLocalOption({required String key, dynamic hint}) =>
      key == kOptionAllowRemoteCmModification ? 'Y' : '';
  @override
  String translate({required String name, required String locale, dynamic hint}) => name;
  @override
  String mainGetAppNameSync({dynamic hint}) => '知迭';
  @override
  String mainGetPeerOptionSync({required String id, required String key, dynamic hint}) => id;
  @override
  bool cmCanElevate({dynamic hint}) => isWindows;
  @override
  String mainSupportedPrivacyModeImpls({dynamic hint}) => '["test"]';
  @override
  String mainGetBuildinOption({required String key, dynamic hint}) =>
      key == kOptionEnablePermChangeInAcceptWindow && readOnly ? 'N' : '';
  @override
  Future<void> cmSwitchPermission({required int connId, required String name,
      required bool enabled, dynamic hint}) async {
    changes.add((connId, name, enabled));
  }
}

Future<void> _loadCmFonts() async {
  final sdk = Platform.environment['FLUTTER_ROOT'];
  for (final (family, paths) in [
    ('Microsoft YaHei UI', ['C:/Windows/Fonts/msyh.ttc', 'C:/Windows/Fonts/msyhbd.ttc']),
    ('MaterialIcons', ['$sdk/bin/cache/artifacts/material_fonts/materialicons-regular.otf']),
    ('Tabbar', ['assets/tabbar.ttf']),
  ]) {
    final loader = FontLoader(family);
    for (final path in paths) {
      loader.addFont(File(path).readAsBytes().then((bytes) => ByteData.view(bytes.buffer)));
    }
    await loader.load();
  }
}

class _Binding extends Fake implements RustdeskImpl {
  String status = '{"on":false}';
  String tokens = '[]';

  @override
  String mainZhidieBridgeStatus({dynamic hint}) => status;

  @override
  String mainZhidieBridgeTokens({dynamic hint}) => tokens;
}

void main() {
  testWidgets('关闭按钮随会话和有效令牌的状态出现或消失', (tester) async {
    final binding = _Binding();
    platformFFI.setBindingForTesting(binding);
    const interval = Duration(milliseconds: 1500);
    await tester.pumpWidget(MaterialApp(
      home: Scaffold(
        body: ZhidieStopAllBridgesButton(interval: interval, onPressed: () {}),
      ),
    ));
    final button = find.text('关闭全部本机桥');
    expect(button, findsNothing);

    binding.status = '{"on":true,"ready":false}';
    await tester.pump(interval);
    expect(button, findsOneWidget);

    binding.status = '{"on":false}';
    binding.tokens = '[{"state":"active","listening":false}]';
    await tester.pump(interval);
    expect(button, findsOneWidget);

    binding.tokens = '[{"state":"revoked"},{"state":"expired"}]';
    await tester.pump(interval);
    expect(button, findsNothing);

    binding.tokens = '{"error":"无法读取令牌记录"}';
    await tester.pump(interval);
    expect(button, findsOneWidget);

    await tester.pumpWidget(const SizedBox.shrink());
  });

  test('更新弹窗显示以构建号为补丁位的版本号和第 N 版', () {
    expect(zhidieUpdateOfferTitle('1.5.40', '40'), '发现新版本 v1.5.40（第 40 版）');
    expect(zhidieUpdateVersionLabel('1.5.39', '39'), 'v1.5.39（第 39 版）');
  });

  if (isWindows || Platform.isMacOS) {
    for (final brightness in Brightness.values) {
      testWidgets('知迭 CM 卡片、计时与权限 · ${brightness.name}', (tester) async {
        final binding = _CmBinding();
        platformFFI.setBindingForTesting(binding);
        isTest = true;
        await initGlobalFFI();
        final server = gFFI.serverModel..hideCm = true;
        final shotDir = Platform.environment['ZHIDIE_SHOT_DIR'] ?? '';
        if (shotDir.isNotEmpty) await tester.runAsync(_loadCmFonts);
        final light = MyTheme.lightTheme;
        final dark = MyTheme.darkTheme;
        applyZhidieTheme();
        tester.view.physicalSize = kConnectionManagerWindowSizeClosedChat;
        tester.view.devicePixelRatio = 1;
        const channel = MethodChannel('window_manager');
        const windowSize = MethodChannel('flutter/windowsize');
        final messenger = tester.binding.defaultBinaryMessenger;
        var positioned = false;
        messenger.setMockMethodCallHandler(channel, (call) async {
          if (call.method == 'setBounds') positioned = true;
          return call.method.startsWith('is') ? false : null;
        });
        messenger.setMockMethodCallHandler(windowSize, (call) async {
          const frame = [0.0, 0.0, 1440.0, 900.0];
          return {'frame': frame, 'scaleFactor': 1.0,
            'screen': {'frame': frame, 'visibleFrame': frame, 'scaleFactor': 1.0}};
        });
        addTearDown(() {
          messenger.setMockMethodCallHandler(channel, null);
          messenger.setMockMethodCallHandler(windowSize, null);
          tester.view.reset();
          MyTheme.lightTheme = light;
          MyTheme.darkTheme = dark;
          isTest = false;
        });

        for (final scene in ['connected', 'waiting', 'disconnected', 'file', 'readonly']) {
          final waiting = scene == 'waiting';
          final ended = scene == 'disconnected';
          final file = scene == 'file';
          binding.readOnly = scene == 'readonly';
          final client = Client(7, !waiting, file, false, '陈思远', '1562345567',
              true, true, false)..file = true;
          server.setShowElevation(waiting);
          server.addConnection({'client': jsonEncode(client)});
          if (ended) server.onClientRemove({'id': '7', 'close': 'false'});
          if (scene == 'connected') {
            final other = Client(8, true, false, false, '林乔', '123456789', true, false, false);
            server.addConnection({'client': jsonEncode(other)});
            server.tabController.jumpTo(0, callOnSelected: false);
            server.clients.last.unreadChatMessageCount.value = 2;
          }
          final key = GlobalKey();
          await tester.pumpWidget(MaterialApp(
            debugShowCheckedModeBanner: false,
            theme: brightness == Brightness.dark ? MyTheme.darkTheme : MyTheme.lightTheme,
            home: Scaffold(body: RepaintBoundary(key: key,
              child: MultiProvider(providers: [
                ChangeNotifierProvider.value(value: server),
                ChangeNotifierProvider.value(value: gFFI.chatModel),
              ], child: zhidieCmBackdrop(ConnectionManager())))),
          ));
          if (isWindows && find.text('更多').evaluate().isNotEmpty) {
            await tester.tap(find.text('更多'));
            await tester.pump();
          }
          await tester.pump(const Duration(seconds: 33));
          await tester.pumpAndSettle();
          expect(positioned, isWindows);
          expect(find.text('ID 156 234 5567'), findsOneWidget);
          if (scene == 'connected') {
            expect(find.text('林乔'), findsOneWidget);
            expect(find.text('2'), findsOneWidget);
          }
          expect(find.text(waiting ? '等待接受' : ended ? '已断开'
              : file ? '文件传输 · 00:00:33' : '远程桌面 · 00:00:33'), findsOneWidget);
          expect(find.byTooltip('收起为提示条'),
              isWindows && !waiting && !ended ? findsOneWidget : findsNothing);
          expect(find.text('允许对方'), file || ended ? findsNothing : findsOneWidget);
          if (!file && !ended) {
            final suffix = binding.readOnly ? '（只读）' : '';
            expect(find.byTooltip('键盘鼠标：已开启$suffix'), findsOneWidget);
            expect(find.byTooltip('声音：已关闭$suffix'), findsOneWidget);
            expect(find.text('屏蔽输入'), isWindows ? findsOneWidget : findsNothing);
          }
          if (waiting) {
            expect(find.text('接受连接'), findsOneWidget);
            expect(find.text('拒绝连接'), findsOneWidget);
            if (isWindows) expect(find.text('接受并提权'), findsOneWidget);
          } else {
            expect(find.text(ended ? '关闭' : '断开连接'), findsOneWidget);
            expect(file ? find.byTooltip('传输记录') : ended
                ? find.byTooltip('聊天') : find.text('聊天'), findsOneWidget);
          }
          if (shotDir.isNotEmpty) {
            await tester.runAsync(() async {
              final boundary = key.currentContext!.findRenderObject() as RenderRepaintBoundary;
              final image = await boundary.toImage(pixelRatio: 2);
              final png = await image.toByteData(format: ui.ImageByteFormat.png);
              image.dispose();
              await File('$shotDir/cm_${scene}_${brightness.name}.png')
                  .writeAsBytes(png!.buffer.asUint8List());
            });
          }
          if (scene == 'connected' || binding.readOnly) {
            binding.changes.clear();
            await tester.tap(find.byIcon(Icons.volume_up_rounded));
            await tester.pump();
            expect(binding.changes, binding.readOnly ? isEmpty : [(7, 'audio', true)]);
            expect(find.byTooltip(binding.readOnly ? '声音：已关闭（只读）' : '声音：已开启'),
                findsOneWidget);
          }
          await tester.pumpWidget(const SizedBox.shrink());
          server.clients.clear();
          server.tabController.clear();
        }
        await tester.pump(const Duration(milliseconds: 500)); // Tab visibility notifications.
      });
    }
  }
}

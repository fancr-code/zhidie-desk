import 'dart:async';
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
import 'package:flutter_hbb/zhidie/zhidie_addon_intro.dart';
import 'package:flutter_hbb/zhidie/zhidie_agent_link.dart';
import 'package:flutter_hbb/zhidie/zhidie_connection_widgets.dart';
import 'package:flutter_hbb/zhidie/zhidie_theme.dart';
import 'package:flutter_hbb/zhidie/zhidie_tray.dart' show zhidieHandleTrayArgs;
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
    if (Platform.isWindows)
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

class _UpdateBinding extends Fake implements RustdeskImpl {
  String status = '{"state":"checking"}';
  String installError = '';
  final requests = <String>[];

  @override
  bool isIncomingOnly({dynamic hint}) => false;

  @override
  Future<String> mainGetVersion({dynamic hint}) async => '1.5.49';

  @override
  String mainZhidieUpdateStatus({dynamic hint}) => status;

  @override
  String mainZhidieUpdateCheck({dynamic hint}) {
    requests.add('check');
    return '';
  }

  @override
  String mainZhidieUpdateInstall({dynamic hint}) {
    requests.add('install');
    return installError;
  }
}

void main() {
  Future<String> installed(String _) async =>
      '{"wanted":true,"state":"installed","version":"1.0.0","error":""}';

  testWidgets('取票后用编码后的票据打开所选云电脑', (tester) async {
    const ticket = 'a+/=?&%#中文';
    final reply = Completer<String>();
    String? requestedDevice;
    Uri? launched;
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: ZhidieAgentLink(
      devices: const [('11', '云电脑一'), ('22', '云电脑二')],
      protocolRegistered: () => true,
      requestInstallStatus: installed,
      requestTicket: (id) {
        requestedDevice = id;
        return reply.future;
      },
      openAgent: (uri) async {
        launched = uri;
        return true;
      },
    ))));
    await tester.tap(find.text('云电脑一'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('云电脑二').last);
    await tester.pumpAndSettle();
    await tester.tap(find.text('打开知迭智能体'));
    await tester.pump();
    expect(requestedDevice, '22');
    expect(launched, isNull);
    reply.complete(jsonEncode({'ticket': ticket}));
    await tester.pumpAndSettle();
    expect(launched.toString(),
        'zhidie-agent://open?device=22&ticket=a%2B%2F%3D%3F%26%25%23%E4%B8%AD%E6%96%87');
    expect(launched?.queryParameters['ticket'], ticket);
    expect(find.textContaining(ticket), findsNothing);
  });

  for (final (reply, message) in [
    ('{"error":"此账号尚未开通"}', '此账号尚未开通，请联系客服'),
    ('{"error":"请先登录"}', '请先登录'),
    ('{"error":"unexpected text"}', '无法打开知迭智能体，请稍后重试'),
    ('{}', '网络错误，请稍后再试'),
  ]) {
    testWidgets('取票失败时显示「$message」且不启动', (tester) async {
      var launches = 0;
      await tester.pumpWidget(MaterialApp(home: Scaffold(body: ZhidieAgentLink(
        devices: const [('11', '云电脑一')],
        protocolRegistered: () => true,
        requestInstallStatus: installed,
        requestTicket: (_) async => reply,
        openAgent: (_) async {
          launches++;
          return true;
        },
      ))));
      await tester.pump();
      await tester.tap(find.text('打开知迭智能体'));
      await tester.pumpAndSettle();
      expect(find.text(message), findsOneWidget);
      expect(find.textContaining('unexpected text'), findsNothing);
      expect(launches, 0);
    });
  }

  testWidgets('协议未注册时显示客服且不调用启动程序', (tester) async {
    final original = ZhidieAddons.state.value;
    addTearDown(() => ZhidieAddons.state.value = original);
    ZhidieAddons.state.value = const ZhidieAddonState(wechat: 'zhidie-test');
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: ZhidieAgentLink(
      devices: const [('11', '云电脑一')],
      protocolRegistered: () => false,
      requestInstallStatus: installed,
      requestTicket: (_) async => throw StateError('unexpected ticket request'),
      openAgent: (uri) async => throw StateError('unexpected launch'),
    ))));
    await tester.pump();
    expect(find.text('这台电脑还没有安装知迭智能体。开通云端智能体后，可以在这里下载。'), findsOneWidget);
    expect(find.textContaining('即将推出'), findsNothing);
    expect(find.textContaining('下载知迭智能体'), findsNothing);
    expect(find.text('联系知迭客服'), findsOneWidget);
    expect(find.text('打开知迭智能体'), findsNothing);
  });

  test('更新弹窗显示以构建号为补丁位的版本号和第 N 版', () {
    expect(zhidieUpdateOfferTitle('1.5.40', '40'), '发现新版本 v1.5.40（第 40 版）');
    expect(zhidieUpdateVersionLabel('1.5.39', '39'), 'v1.5.39（第 39 版）');
  });

  testWidgets('Mac 更新显示密码说明，授权取消后可直接重试安装', (tester) async {
    final binding = _UpdateBinding()
      ..status = '{"state":"available","current_build":49,"build":50}';
    platformFFI.setBindingForTesting(binding);
    await tester.pumpWidget(MaterialApp(
      theme: ThemeData(extensions: [ColorThemeExtension.light]),
      home: const Scaffold(body: ZhidieUpdateSidebar(child: ZhidieUpdateSettings())),
    ));
    await tester.pumpAndSettle();
    await tester.tap(find.text('检查更新'));
    await tester.pumpAndSettle();
    expect(find.textContaining('安装时可能需要输入这台 Mac 的登录密码'), findsOneWidget);
    const cancelled = '已取消管理员授权，请重试并输入密码';
    binding.status = '{"state":"failed","failed_op":"install","error":"$cancelled"}';
    await tester.tap(find.text('立即更新'));
    await tester.pumpAndSettle();
    expect(find.text(cancelled), findsOneWidget);
    await tester.tap(find.text('重试'));
    await tester.pumpAndSettle();
    expect(binding.requests, ['check', 'install', 'install']);
    await tester.tap(find.text('关闭'));
    await tester.pumpAndSettle();
    await tester.pumpWidget(const SizedBox.shrink());
  }, skip: !isMacOS);

  testWidgets('检查失败不误报最新版，重试只检查，读取异常仍可重试', (tester) async {
    final binding = _UpdateBinding();
    platformFFI.setBindingForTesting(binding);
    // The app-wide update poller outlives both the settings and dialog widgets.
    final timers = <Timer>[];
    try {
      await runZoned(() async {
        await tester.pumpWidget(MaterialApp(
          navigatorKey: globalKey,
          theme: ThemeData(extensions: [ColorThemeExtension.light]),
          home: const Scaffold(body: Column(children: [
            ZhidieUpdateSidebar(child: SizedBox.shrink()),
            ZhidieUpdateSettings(),
          ])),
        ));
        await tester.pumpAndSettle();
        expect(find.text('自动检查更新'), findsNothing);
        await tester.tap(find.text('检查更新'));
        await tester.pump();
        expect(find.text('正在检查…'), findsOneWidget);
        binding.status = '{"state":"failed","failed_op":"check","build":50}';
        await tester.pump(const Duration(milliseconds: 1500));
        await tester.pumpAndSettle();
        expect(find.text('已是最新版本'), findsNothing);
        expect(find.text('检查更新失败，请检查网络后重试'), findsOneWidget);
        await tester.pump(const Duration(seconds: 3));

        const channel = MethodChannel('window_manager');
        final messenger = tester.binding.defaultBinaryMessenger;
        var shownWhileHidden = false;
        messenger.setMockMethodCallHandler(channel, (call) async {
          if (call.method == 'show') shownWhileHidden = !tester.binding.framesEnabled;
          return call.method.startsWith('is') ? false : null;
        });
        addTearDown(() {
          messenger.setMockMethodCallHandler(channel, null);
          tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
        });
        tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
        expect(zhidieHandleTrayArgs(['--zhidie-tray', 'check-update']), isTrue);
        await tester.pump(Duration.zero);
        expect(shownWhileHidden, isTrue);
        expect(binding.requests, ['check']);
        tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
        await tester.pumpAndSettle();
        expect(binding.requests, ['check', 'check']);
        expect(find.text('检查更新失败，请检查网络后重试'), findsOneWidget);
        await tester.pump(const Duration(seconds: 3));
        await tester.pumpAndSettle();
        await tester.tap(find.text('更新失败'));
        await tester.pumpAndSettle();
        binding.requests.clear();
        binding.status = 'invalid';
        final retry = find.widgetWithText(ElevatedButton, '重试');
        await tester.tap(retry);
        await tester.pumpAndSettle();
        expect(binding.requests, ['check']);
        await tester.pump(const Duration(seconds: 5));
        await tester.pumpAndSettle();
        expect(find.text('软件更新'), findsOneWidget);
        expect(find.widgetWithText(OutlinedButton, '重试'), findsOneWidget);
        expect(retry, findsOneWidget);
        binding.status = '{"state":"idle","failed_op":"","build":0}';
        await tester.tap(retry);
        await tester.pumpAndSettle();
        expect(binding.requests, ['check']);
        expect(find.text('已是最新版本'), findsOneWidget);

        binding.status = '{"state":"available","failed_op":"","build":50}';
        await tester.pump(const Duration(seconds: 2));
        await tester.pumpAndSettle();
        expect(find.text('立即更新'), findsOneWidget);
        expect(find.text('更新失败'), findsNothing);

        const running = '安装程序仍在运行，请等它结束或关闭后再试';
        for (final (status, error) in [
          ('{"state":"failed","failed_op":"install"}', running),
          ('{"state":"failed"}', ''),
        ]) {
          binding.status = status;
          binding.installError = error;
          await tester.pump(const Duration(seconds: 2));
          await tester.pumpAndSettle();
          await tester.tap(retry);
          await tester.pumpAndSettle();
          if (error.isNotEmpty) {
            expect(find.text(running), findsOneWidget);
          }
        }
        expect(binding.requests, ['check', 'install', 'install']);
        await tester.tap(find.text('关闭'));
        await tester.pumpAndSettle();
        binding.status = '{"state":"idle","build":0}';
        await zhidieCheckUpdateFromTray(globalKey.currentContext);
        await tester.pumpAndSettle();
        expect(find.text('已是最新版本'), findsOneWidget);
        await tester.pump(const Duration(seconds: 3));
      }, zoneSpecification: ZoneSpecification(
        createPeriodicTimer: (self, parent, zone, duration, callback) {
          final timer = parent.createPeriodicTimer(zone, duration, callback);
          timers.add(timer);
          return timer;
        },
      ));
    } finally {
      for (final timer in timers) {
        timer.cancel();
      }
    }
  }, skip: !isWindows);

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

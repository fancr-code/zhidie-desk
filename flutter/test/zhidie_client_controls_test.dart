import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart' show ColorThemeExtension, globalKey;
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/zhidie/zhidie_addon_intro.dart';
import 'package:flutter_hbb/zhidie/zhidie_agent_link.dart';
import 'package:flutter_hbb/zhidie/zhidie_tray.dart' show zhidieHandleTrayArgs;
import 'package:flutter_hbb/zhidie/zhidie_update.dart';
import 'package:flutter_test/flutter_test.dart';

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
}

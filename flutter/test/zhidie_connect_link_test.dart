import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart' show MyTheme, globalKey, initGlobalFFI, initUniLinks, isTest, listenUniLinks;
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/zhidie/zhidie_connect_link.dart';
import 'package:flutter_hbb/zhidie/zhidie_go.dart';
import 'package:flutter_test/flutter_test.dart';

class _GoBinding extends Fake implements RustdeskImpl {
  int redemptions = 0;
  String reply = '';
  String status = '{"state":"waiting"}';

  @override
  bool isIncomingOnly({dynamic hint}) => false;
  @override
  bool isDisableAb({dynamic hint}) => true;
  @override
  bool isDisableGroupPanel({dynamic hint}) => true;
  @override
  String getLocalFlutterOption({required String k, dynamic hint}) => '';
  @override
  String mainGetLocalOption({required String key, dynamic hint}) => '';
  @override
  String translate({required String name, required String locale, dynamic hint}) => name;

  @override
  String mainZhidieGoRedeem({required String ticket, dynamic hint}) {
    redemptions++;
    return reply;
  }

  @override
  String mainZhidieGoStatus({dynamic hint}) => status;
}

// Flutter 3.44 as patched for the Mac build no longer stops frames for a hidden app.
bool get _framesRunWhileHidden => isMacOS;

void main() {
  const prefix = 'zhidiedesk://zhidie-connect/';

  test('客服机位只传本次确认和调试密码，不携带账号令牌', () {
    for (final consent in [false, true]) {
      final method = zhidieLinkLoginMethod(
        id: 'peer17', ref: 'vm:17', api: 'https://platform.invalid',
        accessToken: 'test-account-token', retryVmGrant: true,
        consent: consent, debugPassword: 'test-debug-password',
      );
      expect(method, startsWith('zhidie-link:'));
      expect(method, isNot(contains('test-account-token')));
      final data = jsonDecode(method.substring('zhidie-link:'.length));
      expect(data['id'], 'peer17');
      expect(data['ref'], 'vm:17');
      expect(data['consent'], consent);
      expect(data['debug_password'], consent ? 'test-debug-password' : null);
    }
  });

  test('a support link requires both a device and its expected slot', () {
    for (final id in ['7', 'Dev_123-test', 'a' * 64]) {
      expect(zhidieConnectTarget(Uri.parse('$prefix$id/vm/123')),
          (id: id, ref: 'vm:123'));
    }
    expect(zhidieConnectTarget(Uri.parse('${prefix}7/host/456')),
        (id: '7', ref: 'host:456'));
    for (final link in [
      prefix,
      '${prefix}vm/',
      '${prefix}vm/vm',
      '${prefix}vm/vm/',
      '$prefix${'a' * 65}',
      '$prefix${'a' * 65}/vm/1',
      '${prefix}vm/extra',
      '${prefix}vm%2Fextra/vm/1',
      '${prefix}vm%0A/vm/1',
      '${prefix}vm/unknown/1',
      '${prefix}vm/vm/01',
      '${prefix}vm/vm/1?password=secret',
      '${prefix}vm/vm/1#token',
      'https://zhidie-connect/vm/vm/1',
      'zhidiedesk://zhidie-go/vm/vm/1',
      'zhidiedesk://user@zhidie-connect/vm/vm/1',
    ]) {
      expect(zhidieConnectTarget(Uri.parse(link)), isNull, reason: link);
    }
  });

  test('a link with only a device is the customer\'s own cloud PC, with no slot',
      () {
    for (final id in ['38040565', 'pc_A-1', 'a' * 64]) {
      expect(zhidieConnectTarget(Uri.parse('$prefix$id')), (id: id, ref: null));
    }
    for (final link in [
      '${prefix}38040565?password=secret',
      '${prefix}38040565#token',
      '${prefix}38040565%2Fvm%2F1',
      '${prefix}3804%200565',
      'zhidiedesk://user@zhidie-connect/38040565',
      'zhidiedesk://zhidie-go/38040565',
    ]) {
      expect(zhidieConnectTarget(Uri.parse(link)), isNull, reason: link);
    }
  });

  test('an own-cloud-PC link follows the list: login, ownership and lease first',
      () async {
    final messages = <String>[];
    final connections = <String>[];
    Future<void> open(String id, {bool isLoggedIn = true}) =>
        zhidieOpenConnectDevice<String>(
          id,
          isLoggedIn: isLoggedIn,
          findDevice: (id) => id == 'other' ? null : id,
          refreshAddressBook: () async {},
          isCurrentAccount: () => true,
          connectDevice: (device) async => connections.add(device),
          notify: messages.add,
          ownCloudPc: true,
          isExpired: (device) => device == 'expired',
        );
    await open('mine', isLoggedIn: false);
    await open('other');
    await open('expired');
    expect(connections, isEmpty);
    expect(messages, [
      '请先在知迭云电脑里登录，再点一次',
      '当前登录的账号下没找到这台云电脑，请确认登录的是租用它的账号，或稍后重试',
      '这台云电脑已到期，请联系客服续费',
    ]);
    await open('mine');
    expect(connections, ['mine']);
    expect(messages, hasLength(3));
  });

  test('a support link is not held back by the lease tag the list uses',
      () async {
    final connections = <String>[];
    await zhidieOpenConnectDevice<String>(
      'expired',
      isLoggedIn: true,
      findDevice: (id) => id,
      refreshAddressBook: () async {},
      isCurrentAccount: () => true,
      connectDevice: (device) async => connections.add(device),
      notify: (message) => fail(message),
      isExpired: (_) => true,
    );
    expect(connections, ['expired']);
  });

  // Only a hidden Windows window cannot schedule frames; skipped where frames keep running.
  testWidgets('a support link shows a hidden window before waiting for a frame',
      (tester) async {
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
    addTearDown(() => tester.binding
        .handleAppLifecycleStateChanged(AppLifecycleState.resumed));
    expect(tester.binding.framesEnabled, isFalse);
    var shown = false;
    final ready = zhidieShowConnectLinkWindow(() async {
      shown = true;
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    });
    expect(shown, isTrue);
    await tester.pump();
    await ready;
  }, skip: _framesRunWhileHidden);

  testWidgets('zhidie-go 唤起隐藏窗口，第二条链接不打断轮询，失败后可重开',
      (tester) async {
    final binding = _GoBinding();
    platformFFI.setBindingForTesting(binding);
    isTest = true;
    await initGlobalFFI();
    await tester.pumpWidget(MaterialApp(navigatorKey: globalKey,
        theme: MyTheme.lightTheme, home: const Scaffold()));
    await tester.pumpAndSettle();
    const channel = MethodChannel('window_manager');
    final messenger = tester.binding.defaultBinaryMessenger;
    var shownWhileHidden = false;
    messenger.setMockMethodCallHandler(channel, (call) async {
      if (call.method == 'show') {
        shownWhileHidden = tester.binding.lifecycleState == AppLifecycleState.hidden &&
            (_framesRunWhileHidden || !tester.binding.framesEnabled);
      }
      return call.method.startsWith('is') ? false : null;
    });
    addTearDown(() {
      messenger.setMockMethodCallHandler(channel, null);
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    });
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
    expect(zhidieHandleGoLink(uriString: 'zhidiedesk://zhidie-go/${'a' * 43}'), isTrue);
    await tester.pump(Duration.zero);
    expect(shownWhileHidden, isTrue);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pump();
    await tester.pump();
    await tester.pump(const Duration(seconds: 1));
    expect(find.text('云电脑准备中，请稍候…'), findsOneWidget);

    const busy = '上一条连接链接正在处理，请稍候再试';
    final second = 'zhidiedesk://zhidie-go/${'b' * 43}';
    expect(zhidieHandleGoLink(uri: Uri.parse(second)), isTrue);
    await tester.pump();
    await tester.pump();
    expect(binding.redemptions, 1);
    expect(find.text(busy), findsOneWidget);
    binding.status = '{"state":"failed","error":"链接无效或已过期"}';
    await tester.pump(const Duration(seconds: 3));
    expect(find.text('链接无效或已过期'), findsOneWidget);

    binding.reply = busy;
    expect(zhidieHandleGoLink(uriString: second), isTrue);
    await tester.pumpAndSettle();
    expect(binding.redemptions, 2);
    expect(find.text(busy), findsOneWidget);
    expect(find.text('无法连接'), findsNothing);
    await tester.pump(const Duration(seconds: 3));
    binding.reply = '链接无效或已过期';
    expect(zhidieHandleGoLink(uriString: second), isTrue);
    await tester.pumpAndSettle();
    expect(binding.redemptions, 3);
    expect(find.text('链接无效或已过期'), findsOneWidget);
    await tester.tap(find.text('关闭'));
    await tester.pumpAndSettle();
  }, skip: !isWindows && !isMacOS);

  testWidgets('冷启动和运行中均接收一次性链接和客服台链接', (tester) async {
    final binding = _GoBinding()..reply = '链接无效或已过期';
    platformFFI.setBindingForTesting(binding);
    isTest = true;
    await initGlobalFFI();
    await tester.pumpWidget(MaterialApp(navigatorKey: globalKey,
        theme: MyTheme.lightTheme, home: const Scaffold()));
    const initial = MethodChannel('uni_links/messages');
    const events = MethodChannel('uni_links/events');
    const window = MethodChannel('window_manager');
    final messenger = tester.binding.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(window,
        (call) async => call.method.startsWith('is') ? false : null);
    messenger.setMockMethodCallHandler(events, (call) async => null);
    final subscription = listenUniLinks();
    addTearDown(() async {
      await subscription?.cancel();
      for (final channel in [initial, events, window]) {
        messenger.setMockMethodCallHandler(channel, null);
      }
    });

    final go = 'zhidiedesk://zhidie-go/${'c' * 43}';
    for (final link in [go, '${prefix}device/vm/7']) {
      for (final cold in [true, false]) {
        if (cold) {
          messenger.setMockMethodCallHandler(initial, (call) async => link);
          expect(await initUniLinks(), isTrue);
        } else {
          await messenger.handlePlatformMessage(events.name,
              const StandardMethodCodec().encodeSuccessEnvelope(link), (_) {});
        }
        await tester.pump(Duration.zero);
        await tester.pumpAndSettle();
        if (link == go) {
          expect(find.text('链接无效或已过期'), findsOneWidget);
          await tester.tap(find.text('关闭'));
          await tester.pumpAndSettle();
        } else {
          expect(find.text('请先登录员工账号'), findsOneWidget);
          await tester.pump(const Duration(seconds: 3));
          expect(find.text('请先登录员工账号'), findsNothing);
        }
      }
    }
    expect(binding.redemptions, 2);
  }, skip: !isWindows && !isMacOS);

  test('logged-out links ask for employee login before looking up the device',
      () async {
    final messages = <String>[];
    await zhidieOpenConnectDevice<String>(
      'vm',
      isLoggedIn: false,
      findDevice: (_) => fail('a logged-out link cannot look up the device'),
      refreshAddressBook: () async => fail('a logged-out link cannot refresh'),
      isCurrentAccount: () => true,
      connectDevice: (_) async => fail('a logged-out link cannot connect'),
      notify: messages.add,
    );
    expect(messages, ['请先登录员工账号']);
  });

  test('logged-in links connect only to a device in the cloud PC list',
      () async {
    final messages = <String>[];
    final connections = <String>[];
    for (final id in ['unknown', 'listed']) {
      await zhidieOpenConnectDevice<String>(
        id,
        isLoggedIn: true,
        findDevice: (id) => id == 'listed' ? id : null,
        refreshAddressBook: () async {
          expect(id, 'unknown');
        },
        isCurrentAccount: () => true,
        connectDevice: (device) async {
          connections.add(device);
        },
        notify: messages.add,
      );
    }
    expect(messages, ['当前账号没有这台云电脑的权限']);
    expect(connections, ['listed']);
  });

  test('a support link connects after the pending refresh lists its device',
      () async {
    final refresh = Completer<void>();
    final messages = <String>[];
    final connections = <String>[];
    var listed = false;
    final open = zhidieOpenConnectDevice<String>(
      'vm',
      isLoggedIn: true,
      findDevice: (id) => listed ? id : null,
      refreshAddressBook: () => refresh.future,
      isCurrentAccount: () => true,
      connectDevice: (device) async => connections.add(device),
      notify: messages.add,
    );
    await Future<void>.delayed(Duration.zero);
    expect(messages, isEmpty);
    expect(connections, isEmpty);
    listed = true;
    refresh.complete();
    await open;
    expect(messages, isEmpty);
    expect(connections, ['vm']);
  });

  testWidgets('a stalled address book refresh reports a timeout',
      (tester) async {
    final refresh = Completer<void>();
    final messages = <String>[];
    final open = zhidieOpenConnectDevice<String>(
      'vm',
      isLoggedIn: true,
      findDevice: (_) => null,
      refreshAddressBook: () => refresh.future,
      isCurrentAccount: () => true,
      connectDevice: (_) async => fail('a timed-out link cannot connect'),
      notify: messages.add,
    );
    await tester.pump(const Duration(seconds: 14));
    expect(messages, isEmpty);
    await tester.pump(const Duration(seconds: 1));
    await open;
    expect(messages, ['地址簿刷新超时，请重试']);
    refresh.complete();
  });
}

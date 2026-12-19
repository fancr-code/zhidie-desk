import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart'
    show MyTheme, SessionID, globalKey, isTest, kMacOSPermChannel;
import 'package:flutter_hbb/common/shared_state.dart' show removeSharedStates;
import 'package:flutter_hbb/desktop/pages/remote_page.dart';
import 'package:flutter_hbb/desktop/widgets/remote_toolbar.dart'
    show ToolbarState;
import 'package:flutter_hbb/desktop/widgets/tabbar_widget.dart';
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/models/model.dart' show FFI;
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/zhidie/zhidie_drop_upload.dart';
import 'package:flutter_hbb/zhidie/zhidie_remote.dart';
import 'package:flutter_hbb/zhidie/zhidie_remote_chrome.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:get/get.dart';

class _Binding extends Fake implements RustdeskImpl {
  @override
  bool isIncomingOnly({dynamic hint}) => false;
  @override
  bool isOutgoingOnly({dynamic hint}) => false;
  @override
  String getLocalFlutterOption({required String k, dynamic hint}) => '';
  @override
  String mainGetLocalOption({required String key, dynamic hint}) => 'Y';
  @override
  String mainGetPeerOptionSync(
      {required String id, required String key, dynamic hint}) => id;
  @override
  String translate({required String name, required String locale, dynamic hint}) => name;
  @override
  bool isDisableAb({dynamic hint}) => true;
  @override
  bool isDisableGroupPanel({dynamic hint}) => true;
  @override
  bool mainIsOptionFixed({required String key, dynamic hint}) => true;
  @override
  Future<bool?> sessionGetToggleOption({required SessionID sessionId,
      required String arg, dynamic hint}) async => arg == 'show-quality-monitor';
  @override
  String sessionGetAuditServerSync({required SessionID sessionId,
      required String typ, dynamic hint}) => 'audit';
  @override
  String sessionGetAuditGuid({required SessionID sessionId, dynamic hint}) => 'session';
  @override
  String sessionGetLastAuditNote({required SessionID sessionId, dynamic hint}) => '';
  @override
  bool willSessionCloseCloseSession({required SessionID sessionId, dynamic hint}) => true;
  @override
  Future<String> mainGetApiServer({dynamic hint}) async => '';
}

class _DropBinding extends _Binding {
  final events = StreamController<EventToUI>();
  final closed = <SessionID>[];
  final sent = <SessionID>[];
  bool? isRemote;
  late SessionID transfer;
  Map<Symbol, dynamic>? added;

  void emit(Map<String, String> event) => events.add(EventToUI.event(jsonEncode(event)));
  void directory(String path) => emit({'name': 'file_dir', 'is_local': 'false',
    'value': jsonEncode({'id': 0, 'path': path, 'entries': []})});

  @override
  dynamic noSuchMethod(Invocation call) {
    final args = call.namedArguments;
    switch (call.memberName) {
      case #sessionAddSync:
        // Checked by the test: an elevated run (CI) gets here inside tester.tap,
        // where expect is not allowed.
        added = args;
        transfer = args[#sessionId] as SessionID;
        return '';
      case #sessionStart: return events.stream;
      case #sessionClose:
        closed.add(args[#sessionId] as SessionID);
        return Future<void>.value();
      case #sessionSendFiles:
        isRemote = args[#isRemote] as bool;
        sent.add(args[#sessionId] as SessionID);
        return Future<void>.value();
      case #sessionReadRemoteDir:
        directory(args[#path] as String);
        return Future<void>.value();
      case #sessionReadLocalDirSync: return Future.value('{"id":0,"path":"/","entries":[]}');
      case #mainGetHomeDir: return Future.value('/');
      case #mainGetCommonSync: return '1';
      case #sessionGetTrackpadSpeed: return Future<int?>.value();
      case #sessionGetRemember: return Future.value(false);
      case #isDisableAccount: return true;
      case #sessionSendMouse:
      case #mainLoadRecentPeers: return Future<void>.value();
      case #peerGetSessionsCount: return 1;
      case #sessionGetKeyboardMode:
      case #sessionGetPeerOption: return Future.value('');
      case #mainGetInputSource:
      case #sessionGetUseAllMyDisplaysForTheRemoteSession:
      case #sessionGetCommonSync: return '';
      case #sessionGetConnToken: return null;
      case #sessionIsKeyboardModeSupported:
      case #isSupportMultiUiSession:
      case #mainGetUseTextureRender:
      case #mainHasGpuTextureRender: return false;
      default: return super.noSuchMethod(call);
    }
  }
}

void main() {
  testWidgets('无密码拖放等待对端点击接受后沿用同一文件会话上传', (tester) async {
    final binding = _DropBinding();
    final messenger = tester.binding.defaultBinaryMessenger;
    var macDropEnabled = false;
    if (isMacOS) {
      messenger.setMockMethodCallHandler(kMacOSPermChannel, (call) async {
        macDropEnabled = call.method == 'enableRemoteFileDrop';
        return macDropEnabled;
      });
    }
    platformFFI.setBindingForTesting(binding);
    isTest = true;
    final remote = FFI(null)..id = 'peer17';
    remote.ffiModel.pi.isSet.value = true;
    remote.ffiModel.waitForFirstImage.value = false;
    final chrome = ZhidieRemoteChromeController()..ffi = remote;
    addTearDown(chrome.dispose);
    await tester.pumpWidget(MaterialApp(home: Scaffold(body:
        ZhidieDropUpload(chrome: chrome, child: const SizedBox.expand()))));
    if (isMacOS) expect(macDropEnabled, isTrue);
    for (final event in [
      const MethodCall('entered', [12.0, 12.0]),
      const MethodCall('updated', [14.0, 14.0]),
      MethodCall('performOperation', [File('pubspec.yaml').absolute.path]),
    ]) {
      await messenger.handlePlatformMessage('desktop_drop',
          const StandardMethodCodec().encodeMethodCall(event), (_) {});
    }
    await tester.pump();
    if (find.text('上传').evaluate().isNotEmpty) {
      await tester.pumpAndSettle();
      await tester.tap(find.text('上传'));
      await tester.pump();
    }
    expect(binding.added?[#isFileTransfer], isTrue);
    expect(binding.added?[#password] == '', isTrue);
    binding.emit({'name': 'msgbox', 'type': 'input-password',
      'title': 'Password Required', 'text': '', 'link': ''});
    await tester.pump();
    binding.emit({'name': 'msgbox', 'type': 'wait-remote-accept-nook',
      'title': 'Prompt', 'text': 'Please wait for the remote side to accept your session request...'});
    await tester.pump(const Duration(seconds: 1));
    expect(binding.closed, isEmpty);
    expect(binding.sent, isEmpty);
    expect(find.text('正在建立文件传输连接…'), findsOneWidget);
    binding.emit({'name': 'peer_info', 'version': '1.4.0', 'username': 'user',
      'hostname': 'peer17', 'platform': 'Windows', 'current_display': '0'});
    binding.directory(r'C:\Users\user');
    await tester.pump(const Duration(seconds: 3));
    expect(binding.sent, [binding.transfer]);
    expect(binding.isRemote, isFalse);
    expect(binding.closed, isEmpty);
    await tester.pumpWidget(const SizedBox.shrink());
    expect(binding.closed, [binding.transfer]);
    await binding.events.close();
  }, skip: !isWindows && !isMacOS);

  test('云电脑账号申请失败保留超时，只有明确登录拒绝才立即失败', () {
    const managed = '这是知迭云电脑，请登录知迭后从「云电脑」连接，或使用客服发出的有效链接';
    String? reason(String type, String title, [String text = '']) =>
        zhidieUploadLoginError({'type': type, 'title': title, 'text': text});
    expect(reason('error', 'Error', managed), isNull);
    expect(reason('error', 'Connection Error', managed), isNull);
    expect(reason('error', 'Login Error', managed), '没有文件传输连接许可，请重新连接');
    expect(reason('error', 'Login Error', 'Offline'), isNull);
    expect(reason('re-input-password', 'Wrong Password'), isNull);
    expect(reason('input-2fa', '2FA Required'), isNull);
  });

  testWidgets('拖入上传收到登录拒绝立即显示安全原因，网络错误仍等待超时', (tester) async {
    platformFFI.setBindingForTesting(_Binding());
    isTest = true;
    final session = FFI(null);
    final reasons = <String>[];
    session.ffiModel.onBackgroundMsgBox = (event) {
      final reason = zhidieUploadLoginError(event);
      if (reason != null) reasons.add(reason);
      return true;
    };
    final receive = session.ffiModel.startEventListener(session.sessionId, 'peer17');
    Future<void> emit(String title, String text) => receive({
      'name': 'msgbox', 'type': 'error', 'title': title, 'text': text,
    });
    await emit('Connection Error', 'Timeout');
    await emit('Login Error', '无法连接授权平台，请检查网络后重试');
    expect(reasons, isEmpty);
    await emit('Login Error', '设备与客服台机位不一致');
    expect(reasons.single, '设备与客服台机位不一致');
    await emit('Login Error', 'secret-password private-grant account-token');
    expect(reasons.last, '没有文件传输连接许可，请重新连接');
  });

  // A maximized remote window dragged off its maximized state takes the saved
  // frame; a strip saved across monitors made it a thin bar.
  test('a strip-shaped saved remote frame restores to the default size', () {
    expect(zhidieRemoteRestoreSize(const Size(3140, 590)), const Size(1280, 720));
    expect(zhidieRemoteRestoreSize(const Size(300, 200)), const Size(1280, 720));
    expect(zhidieRemoteRestoreSize(const Size(974, 1159)), const Size(974, 1159));
    expect(zhidieRemoteRestoreSize(const Size(3440, 1440)), const Size(3440, 1440));
  });

  testWidgets('左键或中键双击关闭会话不会误断移到原位的下一台', (tester) async {
    platformFFI.setBindingForTesting(_Binding());
    final closed = <String>[];
    final tabs = DesktopTabController(tabType: DesktopTabType.remoteScreen,
        onRemoved: (_, id) => closed.add(id));
    for (final id in ['A', 'B', 'C', 'D']) {
      final page = RemotePage(id: id, toolbarState: ToolbarState());
      addTearDown(page.zhidieChrome.dispose);
      addTearDown(() => removeSharedStates(id));
      tabs.add(TabInfo(key: id, label: id, page: page,
          onTabCloseButton: () => tabs.closeBy(id)));
    }
    tabs.jumpTo(0);
    await tester.pumpWidget(MaterialApp(theme: MyTheme.lightTheme,
      home: Scaffold(body: ZhidieRemoteWindow(tabs: tabs, onClose: () async => false,
          onTabMenu: (_, __, ___) {}, child: const SizedBox.expand()))));
    if (isMacOS) {
      for (final label in ['最小化', '最大化', '还原', '关闭窗口']) {
        expect(find.byTooltip(label), findsNothing);
      }
      expect(tester.getTopLeft(find.byTooltip('关闭会话').first).dx, greaterThan(78));
    }
    final position = tester.getCenter(find.byTooltip('关闭会话').first);
    for (final (button, start) in [(kPrimaryMouseButton, 0), (kMiddleMouseButton, 600)]) {
      final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse, buttons: button);
      await mouse.addPointer(location: position);
      for (final ms in [start, start + 100]) {
        final stamp = Duration(milliseconds: ms);
        await mouse.down(position, timeStamp: stamp);
        await mouse.up(timeStamp: stamp);
        await tester.pump(const Duration(milliseconds: 100));
      }
      await mouse.removePointer();
      expect(closed, button == kPrimaryMouseButton ? ['A'] : ['A', 'B']);
    }
    expect(find.text('C'), findsOneWidget);
    await tester.pumpWidget(const SizedBox.shrink());
  }, skip: !isWindows && !isMacOS);

  testWidgets('性能浮层没有画面帧时不显示虚假的零延迟', (tester) async {
    platformFFI.setBindingForTesting(_Binding());
    isTest = true;
    final ffi = FFI(null);
    final chrome = ZhidieRemoteChromeController();
    addTearDown(chrome.dispose);
    await ffi.qualityMonitorModel.checkShowQualityMonitor(ffi.sessionId);
    for (final fps in [null, '0', '0 0', '0 30']) {
      ffi.qualityMonitorModel.data
        ..fps = fps
        ..delay = '38';
      await tester.pumpWidget(MaterialApp(home: Stack(children: [
        zhidieQualityMonitorOverlay(ffi, chrome, (child) => child),
      ])));
      expect(find.text('0 ms'), findsNothing);
      expect(find.text(fps == '0 30' ? '38 ms' : '—'), findsOneWidget);
    }
    await tester.pumpWidget(const SizedBox.shrink());
  }, skip: !isWindows && !isMacOS);

  testWidgets('填写结束备注后断开原会话', (tester) async {
    platformFFI.setBindingForTesting(_Binding());
    isTest = true;
    final closed = <String>[];
    final tabs = Get.put(DesktopTabController(tabType: DesktopTabType.remoteScreen,
        onRemoved: (_, id) => closed.add(id)));
    addTearDown(() => Get.delete<DesktopTabController>());
    tabs.add(TabInfo(key: 'A', label: 'A', page: const SizedBox()));
    final chrome = ZhidieRemoteChromeController()..ffi = (FFI(null)..id = 'A');
    addTearDown(chrome.dispose);
    await tester.pumpWidget(MaterialApp(navigatorKey: globalKey, theme: MyTheme.lightTheme,
        home: const Scaffold()));
    final disconnecting = chrome.disconnect();
    await tester.pumpAndSettle();
    await tester.enterText(find.byType(TextField), '已完成');
    expect(closed, isEmpty);
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    await disconnecting;
    expect(closed, ['A']);
    await tester.pump(const Duration(milliseconds: 100));
  }, skip: !isWindows && !isMacOS);
}

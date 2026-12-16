import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/models/server_model.dart';
import 'package:flutter_hbb/zhidie/zhidie_connection_widgets.dart';
import 'package:flutter_hbb/zhidie/zhidie_remote_layout.dart';
import 'package:flutter_hbb/zhidie/zhidie_tray.dart';
import 'package:flutter_hbb/zhidie/zhidie_ui_prefs.dart';
import 'package:flutter_hbb/zhidie/zhidie_update.dart';
import 'package:flutter_test/flutter_test.dart';

class _Binding extends Fake implements RustdeskImpl {
  final options = <String, String>{};
  final closed = <int>[];

  @override
  bool isIncomingOnly({dynamic hint}) => false;

  @override
  Future<void> cmCloseConnection({required int connId, dynamic hint}) async {
    closed.add(connId);
  }

  @override
  String mainGetLocalOption({required String key, dynamic hint}) =>
      options[key] ?? '';
}

// Dialog styling on macOS needs the client/host role even in isolated widget tests.
void setUpZhidieClientBinding() => platformFFI.setBindingForTesting(_Binding());

void main() {
  final binding = _Binding();

  setUp(() {
    platformFFI.setBindingForTesting(binding);
    binding.options.clear();
  });

  test('知迭桌面入口统一使用平台能力判断', () {
    // 按文件和完整行逐次核销，同样的判断再写一次也会报错。
    final allowed = <String, List<String>>{
      // 平台常量、系统版本、便携版和窗口位置、缩放边框。
      'common.dart': [
        "final isWindows = isWindows_;",
        "if (isWindows && position != null) {",
        "if (isWindows || isLinux) {",
        "if (isWindows) {",
        "if (!isWindows) {",
        "if (!isWindows) {",
        "isWindows &&",
        "final magicWidth = isWindows ? 11.0 : 2.0;",
        "List<ResizeEdge>? get windowManagerEnableResizeEdges => isWindows",
        "List<SubWindowResizeEdge>? get subWindowManagerEnableResizeEdges => isWindows",
      ],
      // 上游焦点、键鼠与纹理像素比例。
      'desktop/pages/remote_page.dart': [
        "if (isWindows || isMacOS) {",
        "if (isWindows) {",
        "if (isWindows || isMacOS) {",
        "if (isWindows &&",
        "} else if (!isWindows || _windowsCanFocusRemoteInput) {",
        "if (isWindows) {",
        "if (isWindows) {",
        "} else if (isWindows) {",
        "} else if (!isWindows) {",
        "if ((isWindows || isMacOS) && _isWindowBlur) {",
        "return isWindows ? dpr : 1.0;",
        "return isWindows ? scale : scale / dpr;",
        "return isWindows ? scale * dpr : scale;",
        "return isWindows ? scale : scale / dpr;",
        "return isWindows ? scale * dpr : scale;",
      ],
      // 上游打印、输入、渲染、服务检测与 Windows 被控端更新。
      'desktop/pages/desktop_setting_page.dart': [
        "if (isWindows &&",
        "if (isWindows && bind.isIncomingOnly() && bind.mainIsInstalled())",
        "final showAutoUpdate = (isWindows && bind.mainIsInstalled()) ||",
        "if (!isWeb && isWindows && !incomingOnly)",
        "if (isWindows)",
        "if (isWindows && !outgoingOnly)",
        "final showRootDir = isWindows && bind.mainIsInstalled();",
        "if (isWindows)",
        "if (isWindows)",
        "offstage: !(isWindows && bind.mainIsInstalled()),",
      ],
      // 文件系统类型与原生滚动速度。
      'desktop/pages/file_manager_page.dart': [
        "controller.options.value.isWindows)) {",
        "controller.options.value.isWindows,",
        "path = PathUtil.join(path, item, controller.options.value.isWindows);",
        "final scale = isWindows ? 2 : 4;",
        "final isPeerWindows = controller.options.value.isWindows;",
        "final isWindows = controller.options.value.isWindows;",
        "if (isWindows && path == '/') {",
        "final list = PathUtil.split(path, isWindows);",
      ],
      // 原生屏幕比例与全屏菜单位置。
      'desktop/widgets/remote_toolbar.dart': [
        "double scale = isWindows ? screen.scaleFactor : 1.0;",
        "if (isWindows && forMenu && isFullscreen) {",
        "if (forMenu && (isLinux || ((isMacOS || isWindows) && isFullscreen))) {",
      ],
      // 平台能力的唯一定义。
      'zhidie/zhidie_platform.dart': [
        "import '../common.dart' show isMacOS, isWeb, isWindows;",
        "bool get zhidieDesktopClient => isWindows || zhidieMacClient;",
        "bool get zhidieDropUploadSupported => isWindows;",
        "bool get zhidieBrandedTray => isWindows;",
      ],
      // 连接管理窗口沿用原有 Win32 布局和交互。
      'zhidie/zhidie_connection_widgets.dart': [
        "Widget zhidieCmBackdrop(Widget child) => !isWindows ? child",
        "Color zhidieCmBackground(Color fallback) => isWindows ? Colors.transparent : fallback;",
        "Widget zhidieCmAppIcon(Widget fallback) => isWindows ? const ZhidieLogo(size: 20) : fallback;",
        "TextStyle zhidiePermissionHeadingStyle(TextStyle fallback) => isWindows",
        "Widget zhidiePermissionGrid(GridView original) => !isWindows ? original : GridView.custom(",
        "bool zhidieConnectionCanChat(Client client) => isWindows && client.authorized &&",
        "isWindows ? const BoxDecoration() : null;",
        "isWindows && (_cloudPc && _cmParties(gFFI.serverModel.clients) < 2 || _cmStillDismissed());",
        "bool zhidieCmAcceptsRemoteInput() => isWindows && _cloudPc;",
        "if (isWindows && _cmBar) await _placeCm(_cmBarSize, topCenter: true);",
        // 第 50 版连接管理卡片改版（被控端会话维护）：Mac 共用卡片样式，Win32 外壳、悬浮条和聊天按钮仍只在 Windows。
        "bool get useZhidieCmStyle => isWindows || isMacOS;",
        "return isWindows ? ZhidieCmShell(child: backdrop) : backdrop;",
        "if (isWindows && !gFFI.chatModel.isShowCMSidePage && !_cmBar) {",
        "if (isWindows && connected) IconButton(",
      ],
      // Windows 注册表。
      'zhidie/zhidie_agent_protocol_native.dart': [
        "if (!Platform.isWindows) return false;",
      ],
      // Win32 进程提权状态。
      'zhidie/zhidie_elevation_native.dart': [
        "if (!Platform.isWindows) return false;",
      ],
      // Windows 被控端本机清理。
      'zhidie/zhidie_host_page.dart': [
        "if (isWindows && _boundName?.isNotEmpty == true)",
      ],
      // 微软雅黑只在 Windows 指定。
      'zhidie/zhidie_theme.dart': [
        "fontFamily: isWindows ? 'Microsoft YaHei UI' : null,",
      ],
      // 对端文件系统的文件名规则。
      'zhidie/zhidie_file_transfer_style.dart': [
        "if (!PathUtil.validName(name.text, controller.options.value.isWindows)) {",
        "name.text, controller.options.value.isWindows));",
      ],
    };
    final paths = {
      ...allowed.keys.where((path) => !path.startsWith('zhidie/')),
      for (final file in Directory('lib/zhidie').listSync(recursive: true))
        if (file is File && file.path.endsWith('.dart'))
          file.path.replaceAll('\\', '/').substring('lib/'.length),
    };
    final violations = <String>[];
    final windows = RegExp(r'\bisWindows\b');
    for (final path in paths) {
      final lines = File('lib/$path').readAsLinesSync();
      for (final (index, line) in lines.indexed) {
        final code = line.trim();
        if (code.startsWith('//') || !windows.hasMatch(code)) continue;
        if (allowed[path]?.remove(code) != true) {
          violations.add('$path:${index + 1}  $code');
        }
      }
    }
    expect(violations, isEmpty, reason: '桌面功能请用 zhidieDesktopClient，Mac 客户端用 '
        'zhidieMacClient，专属功能用 zhidieAgentSupported、zhidieLanSupported、'
        'zhidieAutoUpdateSupported、zhidieBrandedTray 或 zhidieDropUploadSupported。'
        '确属原生平台差异时，请在白名单注明原因。');
  });

  testWidgets('全部断开只在确认后关闭列出的连接', (tester) async {
    Client client(int id, String name) =>
        Client(id, true, false, false, name, 'ID$id', true, true, true);
    final clients = [client(1, '小张'), client(2, '')];
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: Builder(
      builder: (context) => TextButton(
        onPressed: () => zhidieDisconnectAll(context, clients),
        child: const Text('全部断开')),
    ))));
    await tester.tap(find.text('全部断开'));
    await tester.pumpAndSettle();
    expect(find.text('小张（ID1）\nID2'), findsOneWidget);
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    expect(binding.closed, isEmpty);
    await tester.tap(find.text('全部断开'));
    await tester.pumpAndSettle();
    clients.add(client(3, '小王'));
    await tester.tap(find.text('确认断开'));
    await tester.pumpAndSettle();
    expect(binding.closed, [1, 2]);
  });

  test('知迭代码不直接构造 Flutter 3.44 已改名的主题类', () {
    // Windows builds on Flutter 3.24, the Mac build on 3.44, where DialogTheme, TabBarTheme and
    // CardTheme became *ThemeData. Derive them from the base theme with copyWith instead.
    final renamed = RegExp(r'\b(DialogTheme|TabBarTheme|CardTheme)\(');
    final offenders = <String>[];
    for (final file in Directory('lib/zhidie').listSync(recursive: true)) {
      if (file is! File || !file.path.endsWith('.dart')) continue;
      final lines = file.readAsLinesSync();
      for (var i = 0; i < lines.length; i++) {
        if (renamed.hasMatch(lines[i])) offenders.add('${file.path}:${i + 1}');
      }
    }
    expect(offenders, isEmpty,
        reason: '请改用 base.dialogTheme.copyWith(...) 这类写法，让 Flutter 3.24 和 3.44 都能编译：$offenders');
  });

  test('UI preference notifications use the latest saved value', () {
    bool notify(String key, String value) => zhidieHandleUiPref(MethodCall(
        'zhidie_pref_changed', {'key': key, 'value': value}));

    binding.options[kZhidieRemoteBarPinnedOption] = 'Y';
    expect(notify(kZhidieRemoteBarPinnedOption, 'Y'), isTrue);
    expect(zhidieRemoteBarPinned.value, isTrue);

    binding.options[kZhidieRemoteBarPinnedOption] = 'N';
    expect(notify(kZhidieRemoteBarPinnedOption, 'Y'), isTrue);
    expect(zhidieRemoteBarPinned.value, isFalse);

    expect(notify('view-style', 'adaptive'), isTrue);
    expect(zhidieRemoteBarPinned.value, isFalse);
    expect(zhidieHandleUiPref(const MethodCall('other')), isFalse);
  });

  test('public tray URIs are consumed through every URI entry point', () {
    for (final action in ['open', 'quit', 'check-update', 'unknown']) {
      final link = 'zhidie://zhidie-tray/$action';
      expect(handleUriLink(uri: Uri.parse(link)), isTrue);
      expect(handleUriLink(uriString: link), isTrue);
      expect(handleUriLink(cmdArgs: [link]), isTrue);
    }
  });

  test('tray startup flag is only recognized as a command-line argument', () {
    expect(zhidieHandleTrayArgs(['--zhidie-tray']), isTrue);
    expect(zhidieHandleTrayArgs(['zhidie://zhidie-tray/quit']), isFalse);
    expect(zhidieHandleTrayArgs(['zhidie://--zhidie-tray/quit']), isFalse);
    expect(zhidieHandleTrayArgs([]), isFalse);
  });

  test('a new version pops the update dialog once', () {
    final prompt = ZhidieUpdatePrompt();
    expect(prompt.next('72/1.5.4', visible: true), 'dialog');
    expect(prompt.next('72/1.5.4', visible: true), isNull);
    expect(prompt.next('73/1.5.5', visible: true), 'dialog');
  });

  test('a hidden window gets one tray notice, then the dialog once shown', () {
    final prompt = ZhidieUpdatePrompt();
    expect(prompt.next('72/1.5.4', visible: false), 'notice');
    expect(prompt.next('72/1.5.4', visible: false), isNull);
    expect(prompt.next('72/1.5.4', visible: true), 'dialog');
    expect(prompt.next('72/1.5.4', visible: true), isNull);
  });
}

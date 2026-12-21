import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/foundation.dart' show debugDefaultTargetPlatformOverride;
import 'package:flutter/rendering.dart' show RenderParagraph, RenderRepaintBoundary;

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/common/hbbs/hbbs.dart';
import 'package:flutter_hbb/common/shared_state.dart' show removeSharedStates;
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/desktop/pages/desktop_setting_page.dart';
import 'package:flutter_hbb/desktop/widgets/tabbar_widget.dart';
import 'package:flutter_hbb/desktop/pages/file_manager_page.dart';
import 'package:flutter_hbb/desktop/pages/remote_page.dart';
import 'package:flutter_hbb/desktop/widgets/remote_toolbar.dart' show ToolbarState;
import 'package:flutter_hbb/models/model.dart' show FFI;
import 'package:flutter_hbb/zhidie/zhidie_remote_chrome.dart';
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/models/file_model.dart';
import 'package:flutter_hbb/zhidie/zhidie_file_transfer_style.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/models/ab_model.dart';
import 'package:flutter_hbb/models/peer_model.dart';
import 'package:flutter_hbb/models/user_model.dart';
import 'package:flutter_hbb/zhidie/zhidie_addon_intro.dart';
import 'package:flutter_hbb/zhidie/zhidie_agent_link.dart';
import 'package:flutter_hbb/zhidie/zhidie_cloud_pc_page.dart';
import 'package:flutter_hbb/zhidie/zhidie_login_page.dart';
import 'package:flutter_hbb/zhidie/zhidie_shell.dart';
import 'package:flutter_hbb/zhidie/zhidie_theme.dart';
import 'package:flutter_hbb/zhidie/zhidie_update.dart';
import 'package:flutter_test/flutter_test.dart' hide isMacOS;
import 'package:get/get.dart' show Get, Inst, RxBool, Rx;
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';

const _passwordPath = '/zhidie/account/password';
const _statePath = '/zhidie/account/state';
const _grantPath = '/zhidie/connect/grant';
const _initialNotice = '这是客服发给你的初始密码，为了账号安全，请先改成只有你知道的密码。';
const _staffMessage = '员工请在客服台「我的知迭」里修改密码';

class _Binding extends Fake implements RustdeskImpl {
  final options = <String, String>{};
  final paths = <String>[];
  final requestAuthorization = <String, String?>{};
  bool staff = false;
  bool addressBookEnabled = false;
  bool incomingOnly = false;
  String selectedBook = '';
  Completer<void>? releaseAuxiliary;
  Completer<void>? releaseCurrentUser;
  int? oldSettingsStatus;
  String apiServer = 'https://example.com';

  @override
  String translate(
          {required String name, required String locale, dynamic hint}) =>
      name;

  @override
  String mainGetLocalOption({required String key, dynamic hint}) =>
      key == kOptionEnableFlutterHttpOnRust ? 'Y' : options[key] ?? '';

  @override
  String mainGetOptionSync({required String key, dynamic hint}) => options[key] ?? '';

  @override
  Future<void> mainSetLocalOption(
      {required String key, required String value, dynamic hint}) async {
    options[key] = value;
  }

  @override
  String getLocalFlutterOption({required String k, dynamic hint}) =>
      k == kOptionCurrentAbName ? selectedBook : '';

  @override
  bool isDisableAb({dynamic hint}) => !addressBookEnabled;

  @override
  bool isDisableGroupPanel({dynamic hint}) => true;

  @override
  bool isDisableAccount({dynamic hint}) => false;

  @override
  bool isDisableSettings({dynamic hint}) => true;

  String updateStatus = '{"state":"disabled"}';

  @override
  String mainZhidieUpdateStatus({dynamic hint}) => updateStatus;

  @override
  Future<String> mainGetVersion({dynamic hint}) async => '1.5.49';

  @override
  bool isIncomingOnly({dynamic hint}) => incomingOnly;

  @override
  bool mainIsInstalled({dynamic hint}) => true;

  @override
  Future<String> mainGetMyId({dynamic hint}) async => '123';

  @override
  Future<String> mainGetUuid({dynamic hint}) async => 'device-uuid';

  @override
  String mainGetLoginDeviceInfo({dynamic hint}) => '{}';

  @override
  Future<String> mainGetApiServer({dynamic hint}) async => apiServer;

  @override
  Future<void> mainClearAb({dynamic hint}) async {}

  @override
  Future<void> mainClearGroup({dynamic hint}) async {}

  @override
  Future<void> mainSaveAb({required String json, dynamic hint}) async {}

  @override
  Future<void> queryOnlines({required List<String> ids, dynamic hint}) async {}

  @override
  Future<void> mainHttpRequest(
      {required String url,
      required String method,
      String? body,
      required String header,
      dynamic hint}) async {
    paths.add(Uri.parse(url).path);
    requestAuthorization[url] = jsonDecode(header)['Authorization'];
  }

  @override
  Future<String?> mainGetHttpStatus({required String url, dynamic hint}) async {
    final path = Uri.parse(url).path;
    final changing = path == _passwordPath;
    final authorization = requestAuthorization[url];
    if (path == '/api/ab/settings' || path == '/api/ab/shared/profiles') {
      await releaseAuxiliary?.future;
    }
    if (path == '/api/currentUser') await releaseCurrentUser?.future;
    final status = path == '/api/ab/settings' && authorization == 'Bearer old-token'
        ? oldSettingsStatus ?? 200 : changing && staff ? 403 : 200;
    final deviceId = authorization == 'Bearer switched-token' ? '10002' : '10001';
    final data = switch (path) {
      '/api/currentUser' => {'name': 'kh1'},
      '/api/ab/personal' => {'guid': 'personal'},
      '/api/ab/peers' => {'total': 1, 'data': [{'id': deviceId, 'alias': '我的测试云电脑'}]},
      '/api/ab/tags/personal' || '/api/ab/tags/shared' => [],
      '/api/ab/settings' => status == 401 ? {'error': 'expired'}
          : {'max_peer_one_ab': oldSettingsStatus == null ? 10 : 0},
      '/api/ab/shared/profiles' => {'total': selectedBook.isEmpty ? 0 : 1, 'data': [
          if (selectedBook.isNotEmpty) {'guid': 'shared', 'name': selectedBook, 'rule': 1},
        ]},
      _ => changing
        ? staff
            ? {'error': _staffMessage}
            : {'ok': true}
        : {
            'type': 'access_token',
            'access_token': 'new-token',
            'user': {'name': 'kh1'}
          },
    };
    return jsonEncode({
      'status_code': status,
      'headers': {'content-type': 'application/json; charset=utf-8'},
      'body': jsonEncode(data),
    });
  }

  final privacyLogs = <String>[];
  final agentStatusIds = <String>[];

  @override
  Future<String> mainZhidieAgentInstallStatus({required String id, dynamic hint}) async {
    agentStatusIds.add(id);
    return '{"state":"none","wanted":false,"version":"","error":""}';
  }

  @override
  Future<String> mainZhidiePrivacyLog({required String id, dynamic hint}) async {
    privacyLogs.add(id);
    return '{"entries":[]}';
  }
}

class _ScreenshotBinding extends _Binding {
  @override
  bool isDisableSettings({dynamic hint}) => false;

  @override
  String translate({required String name, required String locale, dynamic hint}) =>
      const {
        'Printer': '打印机', 'Name': '名称', 'Modified': '修改时间', 'Size': '大小',
        'Settings': '设置', 'General': '常规', 'Security': '安全', 'Network': '网络',
        'Display': '显示', 'Account': '账号', 'About': '关于', 'Service': '服务',
        'Stop': '停止', 'Theme': '主题', 'Light': '浅色', 'Dark': '深色',
        'Follow System': '跟随系统', 'Language': '语言', 'Default': '默认',
        'Hardware Codec': '硬件编解码', 'Enable hardware codec': '启用硬件编解码',
        'Audio Input Device': '音频输入设备', 'System Sound': '系统声音',
        'Recording': '录制', 'Other': '其他', 'Directory': '目录',
        'Confirm before closing multiple tabs': '关闭多个标签页前确认',
        'Automatically record incoming sessions': '自动录制传入会话',
        'Automatically record outgoing sessions': '自动录制传出会话',
      }[name] ?? name;

  @override
  dynamic noSuchMethod(Invocation call) => switch (call.memberName) {
    #mainLoadRecentPeers || #mainSetOption => Future<void>.value(),
    #mainZhidieLanServers => Future.value(
        '{"servers":[],"downloads":{},"install_url":""}'),
    #mainZhidieSshList => '[]',
    #getDoubleClickTime => 500,
    #mainGetPeerOptionSync => '设计工作站',
    #mainGetPeerOption => Future.value(''),
    #versionToNumber => call.namedArguments[#v] == '' ? 0 : 1,
    #mainCurrentIsWayland || #sessionGetToggleOptionSync => false,
    #mainGetDisplays || #sessionGetCommonSync => '',
    #sessionGetViewStyle => Future.value(kRemoteViewStyleAdaptive),
    #sessionGetImageQuality => Future.value(kRemoteImageQualityBalanced),
    #mainGetOption || #mainGetCommon || #mainHandleWaylandScreencastRestoreToken => Future.value(''),
    #mainGetLangs => Future.value('[["zh-cn","简体中文"]]'),
    #mainGetSoundInputs => Future.value(<String>[]),
    #mainSupportRemoveWallpaper => Future.value(false),
    #mainGetBuildinOption || #mainGetOptionSync || #mainVideoSaveDirectory => '',
    #isOutgoingOnly || #mainIsOptionFixed || #mainHasVram => false,
    #mainHasHwcodec || #mainAudioSupportLoopback || #isCustomClient ||
    #mainIsInstalledDaemon || #mainGetUseTextureRender => true,
    _ => super.noSuchMethod(call),
  };
}

File? _screenshotFont() {
  if (Platform.isWindows) {
    final file = File(r'C:\Windows\Fonts\msyh.ttc');
    return file.existsSync() ? file : null;
  }
  final fonts = Directory('/System/Library/Fonts');
  if (!fonts.existsSync()) return null;
  final files = fonts.listSync(recursive: true).whereType<File>();
  for (final name in ['PingFang', 'Hiragino', 'ヒラギノ角ゴシック']) {
    for (final file in files) {
      if (file.uri.pathSegments.last.contains(name) &&
          RegExp(r'\.(ttc|ttf|otf)$').hasMatch(file.path)) return file;
    }
  }
  return null;
}

http.Response _jsonResponse(Map<String, dynamic> body, [int status = 200]) =>
    http.Response.bytes(utf8.encode(jsonEncode(body)), status,
        headers: {'content-type': 'application/json; charset=utf-8'});

void main() {
  final binding = _Binding();
  setUpAll(() async {
    isTest = true;
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
  });

  setUp(() {
    binding.options.clear();
    binding.updateStatus = '{"state":"disabled"}';
    binding.privacyLogs.clear();
    binding.agentStatusIds.clear();
    binding.paths.clear();
    binding.requestAuthorization.clear();
    binding.staff = false;
    binding.addressBookEnabled = false;
    binding.incomingOnly = false;
    binding.selectedBook = '';
    binding.releaseAuxiliary = null;
    binding.releaseCurrentUser = null;
    binding.oldSettingsStatus = null;
    binding.apiServer = 'https://example.com';
    gFFI.userModel.userName.value = '';
    gFFI.abModel.abPullError.value = '列表暂不可用';
  });

  Future<void> mount(WidgetTester tester, Widget body) async {
    await tester.pumpWidget(MaterialApp(
      navigatorKey: globalKey,
      theme: ThemeData(extensions: [ColorThemeExtension.light]),
      home: Scaffold(body: body),
    ));
  }

  Future<void> openMenu(WidgetTester tester, {String username = 'kh1'}) async {
    binding.options['access_token'] = 'old-token';
    gFFI.userModel.userName.value = username;
    await http.runWithClient(
      () => mount(tester, const ZhidieCloudPcPage()),
      () => MockClient(
          (_) async => _jsonResponse({'password_change_required': false})),
    );
    await tester.tap(find.byTooltip('账号'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('修改密码'));
    await tester.pumpAndSettle();
  }

  Future<void> fill(
      WidgetTester tester, String password, String confirmation) async {
    await tester.enterText(find.widgetWithText(TextField, '原密码'), 'Original1');
    await tester.enterText(find.widgetWithText(TextField, '新密码'), password);
    await tester.enterText(
        find.widgetWithText(TextField, '确认新密码'), confirmation);
    await tester.tap(find.text('确认修改'));
    await tester.pumpAndSettle();
  }

  Future<void> closeOptionalDialog(WidgetTester tester) async {
    final cancel = find.text('取消');
    if (cancel.evaluate().isNotEmpty) {
      await tester.tap(cancel);
      await tester.pumpAndSettle();
    }
    await tester.pumpWidget(const SizedBox.shrink());
  }

  testWidgets('禁用设置时仍提示可用新版', (tester) async {
    const channel = MethodChannel('window_manager');
    final messenger = tester.binding.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(channel, (call) async => call.method == 'isVisible');
    addTearDown(() => messenger.setMockMethodCallHandler(channel, null));
    binding.updateStatus = '{"state":"available","version":"1.5.50","build":50,'
        '"failed_op":""}';
    await mount(tester, const ZhidieCloudPcPage());
    await tester.pumpAndSettle();
    expect(find.text('立即更新'), findsOneWidget);
    await tester.tap(find.text('稍后'));
    await tester.pumpAndSettle();
    expect(find.text('设置'), findsNothing);
    expect(find.text('发现新版本 v1.5.50（第 50 版）'), findsOneWidget);
    await tester.pumpWidget(const SizedBox.shrink());
  }, skip: !Platform.isWindows);

  testWidgets('从账号菜单打开改密，校验密码并用新密码重新登录', (tester) async {
    await openMenu(tester);
    expect(find.textContaining('8–32 位'), findsOneWidget);
    for (final invalid in [
      'short1',
      'lettersOnly',
      '12345678',
      '${'a1' * 16}b'
    ]) {
      await fill(tester, invalid, invalid);
      expect(find.text('新密码须为 8–32 位，并至少包含一个字母和一个数字'), findsOneWidget);
    }
    await fill(tester, 'Original1', 'Original1');
    expect(find.text('新密码不能与原密码相同'), findsOneWidget);
    await fill(tester, 'Replacement2', 'Different3');
    expect(find.text('两次输入的新密码不一致'), findsOneWidget);
    expect(binding.paths, isEmpty);

    final newPassword = 'New2' * 8;
    final requests = <http.Request>[];
    await http.runWithClient(
      () => fill(tester, newPassword, newPassword),
      () => MockClient((request) async {
        requests.add(request);
        if (request.url.path == _passwordPath) {
          return _jsonResponse({'ok': true});
        }
        return _jsonResponse({
          'type': 'access_token',
          'access_token': 'new-token',
          'user': {'name': 'kh1'},
        });
      }),
    );
    expect(binding.paths, isEmpty);
    expect(requests.map((r) => r.url.path), [_passwordPath, '/api/login']);
    expect(requests.map((r) => r.url.scheme), everyElement('https'));
    expect(requests.map((r) => r.followRedirects), everyElement(isFalse));
    expect(requests.first.headers['authorization'], 'Bearer old-token');
    expect(jsonDecode(requests.first.body),
        {'old_password': 'Original1', 'new_password': newPassword});
    final relogin = jsonDecode(requests.last.body);
    expect(relogin['username'], 'kh1');
    expect(relogin['password'], newPassword);
    expect(requests.last.headers['authorization'], isNull);
    expect(binding.options['access_token'], 'new-token');
    expect(find.text('密码已修改'), findsOneWidget);
    await tester.pump(const Duration(seconds: 3));
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('员工从同一菜单进入并看到平台的拒绝提示', (tester) async {
    binding.staff = true;
    await openMenu(tester, username: 'agent1');
    await http.runWithClient(
      () => fill(tester, 'Replacement2', 'Replacement2'),
      () =>
          MockClient((_) async => _jsonResponse({'error': _staffMessage}, 403)),
    );
    expect(find.text(_staffMessage), findsOneWidget);
    expect(binding.paths, isEmpty);
    expect(binding.options['access_token'], 'old-token');
    await closeOptionalDialog(tester);
  });

  testWidgets('改密失败显示中文原因，不显示服务器异常原文', (tester) async {
    await openMenu(tester);
    for (final (error, prompt) in [
      ('incorrect old password', '原密码不正确，请重新输入'),
      ('unexpected details', '暂时无法修改密码，请稍后再试'),
    ]) {
      await http.runWithClient(
        () => fill(tester, 'Replacement2', 'Replacement2'),
        () => MockClient((_) async => _jsonResponse({'error': error}, 400)),
      );
      expect(find.text(prompt), findsOneWidget);
      expect(find.textContaining(error), findsNothing);
    }
    await closeOptionalDialog(tester);
  });

  testWidgets('改密绝不向 HTTP 地址提交密码和令牌', (tester) async {
    binding.apiServer = 'http://example.com';
    try {
      await openMenu(tester);
      await fill(tester, 'Replacement2', 'Replacement2');
      expect(binding.paths, isEmpty);
      expect(binding.options['access_token'], 'old-token');
    } finally {
      await tester.pump(const Duration(seconds: 3));
      await closeOptionalDialog(tester);
    }
  });

  testWidgets('TLS 握手失败后不会用通用 Rust 通道重发改密', (tester) async {
    await openMenu(tester);
    var attempts = 0;
    await http.runWithClient(
      () => fill(tester, 'Replacement2', 'Replacement2'),
      () => MockClient((request) async {
        attempts++;
        throw const HandshakeException('certificate verification failed');
      }),
    );
    expect(binding.paths, isEmpty);
    expect(attempts, 1);
    expect(find.text('暂时无法修改密码，请稍后再试'), findsOneWidget);
    expect(binding.options['access_token'], 'old-token');
    await closeOptionalDialog(tester);
  });

  testWidgets('改密成功后重登遇到证书错误，退出旧会话且不走通用通道', (tester) async {
    await openMenu(tester);
    final paths = <String>[];
    await http.runWithClient(
      () => fill(tester, 'Replacement2', 'Replacement2'),
      () => MockClient((request) async {
        paths.add(request.url.path);
        if (request.url.path == _passwordPath) {
          return _jsonResponse({'ok': true});
        }
        throw const HandshakeException('certificate verification failed');
      }),
    );
    expect(paths, [_passwordPath, '/api/login']);
    expect(binding.paths, isEmpty);
    expect(binding.options['access_token'], isEmpty);
    expect(find.text('密码已修改，请用新密码重新登录'), findsOneWidget);
    await tester.pump(const Duration(seconds: 3));
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('账号服务地址带尾部斜杠时保留前缀并正确拼接路径', (tester) async {
    binding.apiServer = 'https://example.com/prefix///';
    final paths = <String>[];
    await http.runWithClient(() async {
      await mount(tester, const ZhidieLoginPage(embedded: true));
      await tester.enterText(find.widgetWithText(TextField, '账号'), 'kh1');
      await tester.enterText(find.widgetWithText(TextField, '密码'), 'Original1');
      await tester.tap(find.text('登 录'));
      await tester.pumpAndSettle();
      await fill(tester, 'Replacement2', 'Replacement2');
    }, () => MockClient((request) async {
          final path = request.url.path;
          paths.add(path);
          if (path.endsWith(_statePath)) {
            return _jsonResponse({'password_change_required': true});
          }
          if (path.endsWith(_passwordPath)) return _jsonResponse({'ok': true});
          return _jsonResponse({
            'type': 'access_token',
            'access_token': 'replacement-token',
            'user': {'name': 'kh1'},
          });
        }));
    await tester.pump(const Duration(seconds: 3));
    await tester.pumpWidget(const SizedBox.shrink());
    expect(paths, ['/prefix$_statePath', '/prefix$_passwordPath', '/prefix/api/login']);
    expect(binding.options['access_token'], 'replacement-token');
  });

  testWidgets('首次登录立即要求改密，只能完成修改或退出登录', (tester) async {
    final checkedTokens = <String?>[];
    await http.runWithClient(() async {
      await mount(tester, const ZhidieLoginPage(embedded: true));
      await tester.enterText(find.widgetWithText(TextField, '账号'), 'kh1');
      await tester.enterText(find.widgetWithText(TextField, '密码'), 'Original1');
      await tester.tap(find.text('登 录'));
      await tester.pumpAndSettle();
    },
        () => MockClient((request) async {
              expect(request.url.path, _statePath);
              checkedTokens.add(request.headers['authorization']);
              return _jsonResponse({'password_change_required': true});
            }));
    expect(checkedTokens, ['Bearer new-token']);
    expect(find.text(_initialNotice), findsOneWidget);
    expect(find.text('取消'), findsNothing);
    await tester.tapAt(const Offset(4, 4));
    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await tester.binding.handlePopRoute();
    await tester.pumpAndSettle();
    expect(find.text(_initialNotice), findsOneWidget);
    await tester.tap(find.text('退出登录'));
    await tester.pumpAndSettle();
    expect(find.text(_initialNotice), findsNothing);
    expect(binding.options['access_token'], isEmpty);
    expect(gFFI.userModel.isLogin, isFalse);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  for (final status in [200, 401]) {
    testWidgets('换账号后补拉通讯录，旧设置请求 HTTP $status 不影响新账号', (tester) async {
      binding.addressBookEnabled = true;
      binding.oldSettingsStatus = status;
      final oldSettings = binding.releaseAuxiliary = Completer<void>();
      final user = gFFI.userModel;
      await gFFI.abModel.reset();
      binding.options['access_token'] = 'old-token';
      user.userName.value = 'account-a';
      final firstPull = UserModel.updateOtherModels(prioritizeCurrentAb: true);
      await tester.pump();
      expect(binding.paths, contains('/api/ab/settings'));
      expect(gFFI.abModel.currentAbPeers.single.id, '10001');

      await user.reset(resetOther: true);
      binding.options['access_token'] = 'switched-token';
      user.userName.value = 'account-b';
      await UserModel.updateOtherModels(prioritizeCurrentAb: true);
      expect(gFFI.abModel.currentAbPeers, isEmpty);

      oldSettings.complete();
      await firstPull;
      expect(gFFI.abModel.currentAbPeers.single.id, '10002');
      expect(gFFI.abModel.abPullError.value, isEmpty);
      expect(user.userName.value, 'account-b');
      expect(binding.options['access_token'], 'switched-token');
      await user.reset(resetOther: true);
    });
  }

  testWidgets('改密检查和辅助请求等待时先显示云电脑，未通过检查不可连接', (tester) async {
    binding.addressBookEnabled = true;
    binding.releaseAuxiliary = Completer<void>();
    await gFFI.abModel.reset();
    final state = Completer<http.Response>();
    final paths = <String>[];
    await http.runWithClient(() async {
      await mount(tester, const ZhidieLoginPage(embedded: true));
      await tester.enterText(find.widgetWithText(TextField, '账号'), 'kh1');
      await tester.enterText(find.widgetWithText(TextField, '密码'), 'Original1');
      await tester.tap(find.text('登 录'));
      await tester.pump();
      expect(binding.paths, containsAll([
        '/api/ab/settings', '/api/ab/shared/profiles', '/api/ab/peers',
      ]));
      await mount(tester, const ZhidieCloudPcPage());
      await tester.pump();
      expect(find.text('我的测试云电脑'), findsWidgets);
      await tester.tap(find.text('进入桌面 →'));
      await tester.pump();
      expect(paths, contains(_statePath));
      expect(paths, isNot(contains(_grantPath)));
      state.complete(_jsonResponse({'password_change_required': true}));
      binding.releaseAuxiliary!.complete();
      await tester.pumpAndSettle();
    }, () => MockClient((request) async {
      paths.add(request.url.path);
      return request.url.path == _statePath ? await state.future : _jsonResponse({});
    }));
    expect(find.text(_initialNotice), findsOneWidget);
    expect(paths, isNot(contains(_grantPath)));
    await tester.tap(find.text('退出登录'));
    await tester.pump();
    expect(gFFI.userModel.isLogin, isFalse);
    await tester.pump(const Duration(seconds: 3));
    await tester.pumpWidget(const SizedBox.shrink());
  });

  void useCloudPc({List<String> tags = const []}) {
    binding.options['access_token'] = 'old-token';
    gFFI.userModel.userName.value = 'kh1';
    final book = LegacyAb();
    book.peers.add(Peer.fromJson({'id': '10001', 'alias': '云电脑一', 'tags': tags}));
    gFFI.abModel.addressbooks[book.name()] = book;
    gFFI.abModel.currentName.value = book.name();
  }

  testWidgets('Mac 从未登录首页完成登录后直接显示已开通的智能体', (tester) async {
    final home = _ScreenshotBinding()..addressBookEnabled = true;
    platformFFI.setBindingForTesting(home);
    Get.put(RxBool(false), tag: 'stop-service');
    addTearDown(() {
      Get.delete<RxBool>(tag: 'stop-service');
      platformFFI.setBindingForTesting(binding);
    });
    await gFFI.abModel.reset();
    final tokens = <String?>[];
    await http.runWithClient(() async {
      await mount(tester, const ZhidieCloudPcPage(generalRemote: true));
      await tester.pumpAndSettle();
      expect(find.text('云端智能体'), findsNothing);
      await tester.tap(find.text('登录'));
      await tester.pumpAndSettle();
      await tester.enterText(find.widgetWithText(TextField, '账号'), 'kh1');
      await tester.enterText(find.widgetWithText(TextField, '密码'), 'Original1');
      await tester.tap(find.text('登 录'));
      await tester.pumpAndSettle();
      expect(find.text('我的测试云电脑'), findsOneWidget);
      expect(find.text('云端智能体'), findsOneWidget);
      expect(tokens, ['Bearer new-token']);
    }, () => MockClient((request) async {
      if (request.url.path != '/zhidie/account/addons') return _jsonResponse({});
      tokens.add(request.headers['authorization']);
      return _jsonResponse({'agent': true, 'agent_desktop': ['macos-arm64']});
    }));
    await tester.pumpWidget(const SizedBox.shrink());
    await gFFI.abModel.reset();
  }, variant: TargetPlatformVariant.only(TargetPlatform.macOS));

  testWidgets('Mac 从账号增值回复识别发布包，已开通且有可用云电脑才显示智能体，撤包后停止轮询', (tester) async {
    useCloudPc();
    binding.apiServer = 'https://api.fancr.top';
    final addons = <String, dynamic>{'agent': true};
    final requests = <http.Request>[];
    final entry = find.text('云端智能体');
    await http.runWithClient(() async {
      await mount(tester, const ZhidieCloudPcPage());
      await tester.pumpAndSettle();
      expect(entry, findsNothing);
      Future<void> refresh(Object desktop, {bool agent = true}) async {
        addons['agent_desktop'] = desktop;
        addons['agent'] = agent;
        expect(await ZhidieAddons.refresh(), isTrue);
        await tester.pumpAndSettle();
      }

      for (final invalid in ['macos-arm64', ['macos-arm64', 1], ['windows-x64']]) {
        await refresh(invalid);
        expect(entry, findsNothing);
      }
      const published = ['windows-x64', 'macos-arm64'];
      binding.incomingOnly = true;
      await refresh(published);
      expect(entry, findsNothing);
      binding.incomingOnly = false;
      await refresh(published, agent: false);
      expect(entry, findsNothing);
      await tester.tap(find.text('服务器直连'));
      await tester.pumpAndSettle();
      expect(find.text('没有服务器？用知迭计算服务器'), findsOneWidget);
      expect(find.textContaining('智能体'), findsNothing);
      await tester.tap(find.text('全部云电脑'));
      await tester.pumpAndSettle();
      final peers = gFFI.abModel.currentAbPeers;
      final pc = peers.single;
      peers.clear();
      peers.addAll([Peer.fromJson({'id': '22', 'platform': 'macOS'}),
        Peer.fromJson({'id': '33', 'tags': ['已到期']})]);
      await refresh(published);
      expect(entry, findsNothing);
      peers.add(pc);
      await tester.pumpAndSettle();
      expect(entry, findsOneWidget);
      expect(requests, isEmpty);
      await tester.tap(entry);
      await tester.pump();
      await tester.pump();
      expect(find.text('正在安装…'), findsOneWidget);
      expect(find.textContaining('下载知迭智能体'), findsNothing);
      await refresh(['windows-x64']);
      await tester.pump(const Duration(seconds: 31));
      expect(entry, findsNothing);
      expect(requests.map((r) => r.url.path), [
        '/zhidie/agent/install-status', '/zhidie/agent/desktop-release',
      ]);
      expect(jsonDecode(requests.first.body), {
        'id': '10001', 'client': {'os': 'macos', 'arch': 'arm64'},
      });
      expect(binding.agentStatusIds, isEmpty);
    }, () => MockClient((request) async {
      if (request.url.path == '/zhidie/account/addons') return _jsonResponse(addons);
      if (!request.url.path.startsWith('/zhidie/agent/')) return _jsonResponse({});
      requests.add(request);
      return _jsonResponse({
        'state': 'installing', 'wanted': true, 'version': '', 'error': '',
        'desktop': {'url': 'https://dl.fancr.top/setup.exe', 'version': '1.0'},
      });
    }));
    await tester.pumpWidget(const SizedBox.shrink());
    await gFFI.abModel.reset();
  }, variant: TargetPlatformVariant.only(TargetPlatform.macOS));

  testWidgets('Mac 安装中被拒后停止轮询，账号确认未开通后隐藏入口', (tester) async {
    useCloudPc();
    binding.apiServer = 'https://api.fancr.top';
    var reads = 0;
    var checks = 0;
    await http.runWithClient(() async {
      await mount(tester, const ZhidieCloudPcPage());
      await tester.pumpAndSettle();
      await tester.tap(find.text('云端智能体'));
      await tester.pump();
      await tester.pump();
      expect(find.text('正在安装…'), findsOneWidget);
      final before = checks;
      await tester.pump(const Duration(seconds: 5));
      await tester.pumpAndSettle();
      expect(find.text('请重新登录'), findsOneWidget);
      expect(find.text('正在安装…'), findsNothing);
      await tester.pump(const Duration(seconds: 31));
      expect(reads, 2);
      expect(checks, before + 1);
      await tester.tap(find.text('重试'));
      await tester.pumpAndSettle();
      expect(checks, before + 2);
      expect(find.text('云端智能体'), findsNothing);
    }, () => MockClient((request) async {
      if (request.url.path == '/zhidie/account/addons') {
        checks++;
        return _jsonResponse({'agent': reads < 3, 'agent_desktop': ['macos-arm64']});
      }
      if (!request.url.path.endsWith('install-status')) return _jsonResponse({});
      if (++reads > 1) return _jsonResponse({}, reads == 2 ? 401 : 403);
      return _jsonResponse({
        'state': 'installing', 'wanted': true, 'version': '', 'error': '',
        'desktop': {'url': 'https://dl.fancr.top/agent.dmg', 'version': '1.0'},
      });
    }));
    await tester.pumpWidget(const SizedBox.shrink());
    await gFFI.abModel.reset();
  }, variant: TargetPlatformVariant.only(TargetPlatform.macOS));

  testWidgets('Mac 安装中补查下载地址被拒，不停在正在安装，可重试', (tester) async {
    useCloudPc();
    binding.apiServer = 'https://api.fancr.top';
    var denied = true;
    await http.runWithClient(() async {
      await mount(tester, const ZhidieCloudPcPage());
      await tester.pumpAndSettle();
      await tester.tap(find.text('云端智能体'));
      await tester.pumpAndSettle();
      expect(find.textContaining('这台云电脑未获授权'), findsOneWidget);
      expect(find.text('正在安装…'), findsNothing);
      denied = false;
      await tester.tap(find.text('重试'));
      await tester.pump();
      await tester.pump();
      expect(find.text('正在安装…'), findsOneWidget);
      expect(find.textContaining('这台云电脑未获授权'), findsNothing);
    }, () => MockClient((request) async {
      if (request.url.path == '/zhidie/account/addons') {
        return _jsonResponse({'agent': true, 'agent_desktop': ['macos-arm64']});
      }
      if (request.url.path.endsWith('desktop-release')) return _jsonResponse({}, denied ? 403 : 503);
      if (!request.url.path.endsWith('install-status')) return _jsonResponse({});
      return _jsonResponse({
        'state': 'installing', 'wanted': true, 'version': '', 'error': '', 'desktop': null,
      });
    }));
    await tester.pumpWidget(const SizedBox.shrink());
    await gFFI.abModel.reset();
  }, variant: TargetPlatformVariant.only(TargetPlatform.macOS));

  testWidgets('Windows 无发布列表仍显示智能体，查询沿用只传设备 ID 的原生接口', (tester) async {
    useCloudPc();
    final requests = <String>[];
    await http.runWithClient(() async {
      await mount(tester, const ZhidieCloudPcPage());
      await tester.pumpAndSettle();
      await tester.tap(find.text('云端智能体'));
      await tester.pumpAndSettle();
    }, () => MockClient((request) async {
      requests.add(request.url.path);
      return _jsonResponse({'agent': true});
    }));
    expect(binding.agentStatusIds, ['10001']);
    expect(requests.where((path) => path.startsWith('/zhidie/agent/')), isEmpty);
    await tester.pumpWidget(const SizedBox.shrink());
    await gFFI.abModel.reset();
  }, variant: TargetPlatformVariant.only(TargetPlatform.windows));

  testWidgets('Mac 补查桌面版后下载 dmg，重新检测可打开，协议启动失败仍能下载', (tester) async {
    useCloudPc();
    binding.apiServer = 'https://api.fancr.top';
    const download = 'https://dl.fancr.top/zhidie/agent/agent-arm64.dmg';
    const channel = MethodChannel('plugins.flutter.io/url_launcher');
    final messenger = tester.binding.defaultBinaryMessenger;
    var registered = false;
    messenger.setMockMethodCallHandler(channel, (call) async =>
        call.method == 'canLaunch' && call.arguments['url'] == 'zhidie-agent://open' && registered);
    addTearDown(() => messenger.setMockMethodCallHandler(channel, null));
    final opened = <Uri>[];
    final requests = <http.Request>[];
    await http.runWithClient(() async {
      await ZhidieAddons.refresh();
      await mount(tester, ZhidieAgentLink(
        devices: const [('10001', '云电脑一')],
        requestTicket: (_) async => '{"ticket":"test"}',
        openAgent: (uri) async {
          opened.add(uri);
          return uri.scheme == 'https';
        },
      ));
      await tester.pumpAndSettle();
      expect(find.text('已安装版本 1.0'), findsOneWidget);
      expect(find.text('下载地址暂时无法获取'), findsOneWidget);
      expect(find.textContaining('开通云端智能体后'), findsNothing);
      await tester.tap(find.text('重新查询'));
      await tester.pumpAndSettle();
      expect(requests.map((r) => r.url.path), [
        '/zhidie/agent/install-status', '/zhidie/agent/desktop-release',
        '/zhidie/agent/install-status', '/zhidie/agent/desktop-release',
      ]);
      expect(jsonDecode(requests.last.body), {
        'id': '10001', 'client': {'os': 'macos', 'arch': 'arm64'},
      });
      await tester.tap(find.text('下载知迭智能体 1.0'));
      await tester.pump();
      registered = true;
      await tester.tap(find.text('已安装，重新检测'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('打开知迭智能体'));
      await tester.pumpAndSettle();
      expect(opened, [Uri.parse(download), Uri.parse('zhidie-agent://open?device=10001&ticket=test')]);
      expect(find.text('下载知迭智能体 1.0'), findsOneWidget);
    }, () => MockClient((request) async {
      if (request.url.path == '/zhidie/account/addons') {
        return _jsonResponse({'agent': true, 'agent_desktop': ['macos-arm64']});
      }
      requests.add(request);
      if (requests.length == 2) return _jsonResponse({}, 503);
      return _jsonResponse(request.url.path.endsWith('install-status')
          ? {'state': 'installed', 'wanted': true, 'version': '1.0', 'error': '', 'desktop': null}
          : {'desktop': {'url': download, 'version': '1.0'}});
    }));
    await tester.pumpWidget(const SizedBox.shrink());
    await gFFI.abModel.reset();
  }, variant: TargetPlatformVariant.only(TargetPlatform.macOS));

  testWidgets('员工取消协助不重发授权，确认后授权失败显示中文提示', (tester) async {
    useCloudPc();
    final grants = <http.Request>[];
    await http.runWithClient(() async {
      await mount(tester, const ZhidieCloudPcPage());
      await tester.pumpAndSettle();
      expect(find.text('使用调试密码协助'), findsOneWidget);
      await tester.tap(find.text('进入桌面 →'));
      await tester.pumpAndSettle();
      expect(find.text('确认客户同意远程协助'), findsOneWidget);
      await tester.tap(find.text('取消'));
      await tester.pumpAndSettle();
      expect(grants, hasLength(1));
      await tester.tap(find.text('进入桌面 →'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('已获同意'));
      await tester.pumpAndSettle();
    }, () => MockClient((request) async {
      if (request.url.path != _grantPath) {
        return _jsonResponse({'staff': true, 'lan': false, 'agent': false});
      }
      grants.add(request);
      return jsonDecode(request.body)['consent'] == true
          ? _jsonResponse({'error': 'unexpected details'}, 403)
          : _jsonResponse({'code': 'consent_required'});
    }));
    expect(grants.map((r) => r.method), everyElement('POST'));
    expect(grants.map((r) => jsonDecode(r.body)['id']), everyElement('10001'));
    expect(grants.map((r) => jsonDecode(r.body)['consent']), [false, false, true]);
    expect(find.text('未获得平台连接授权，请稍后重试'), findsOneWidget);
    expect(find.textContaining('unexpected details'), findsNothing);
    await tester.pump(const Duration(seconds: 3));
    await tester.pumpWidget(const SizedBox.shrink());
    await gFFI.abModel.reset();
  });

  testWidgets('客户不显示协助入口，跨过访问截止后下一次轮询禁用连接', (tester) async {
    final cutoff = DateTime.now().millisecondsSinceEpoch ~/ 1000 + 3;
    useCloudPc(tags: ['访问截止:$cutoff']);
    await http.runWithClient(() async {
      await mount(tester, const ZhidieCloudPcPage());
      await tester.pumpAndSettle();
    }, () => MockClient((_) async =>
        _jsonResponse({'staff': false, 'lan': false, 'agent': false})));
    expect(find.text('使用调试密码协助'), findsNothing);
    expect(find.byTooltip('更多操作'), findsNothing);
    expect(tester.widget<TextButton>(
        find.widgetWithText(TextButton, '进入桌面 →')).onPressed, isNotNull);
    // DateTime.now follows wall time even when pump advances the polling timer.
    await tester.runAsync(() => Future<void>.delayed(Duration(
        milliseconds: cutoff * 1000 - DateTime.now().millisecondsSinceEpoch + 50)));
    await tester.pump(const Duration(seconds: 6));
    expect(find.text('已到期'), findsWidgets);
    expect(find.text('进入桌面 →'), findsNothing);
    expect(tester.widget<TextButton>(
        find.widgetWithText(TextButton, '已到期，请联系客服')).onPressed, isNull);
    await tester.pumpWidget(const SizedBox.shrink());
    await gFFI.abModel.reset();
  });

  testWidgets('空云电脑列表不展示底层异常', (tester) async {
    gFFI.abModel.abPullError.value = 'unexpected details';
    await mount(tester, const ZhidieCloudPcPage());
    await tester.pump();
    expect(find.textContaining('unexpected details'), findsNothing);
    expect(find.textContaining('请检查网络后点刷新'), findsWidgets);
    gFFI.userModel.networkError.value = 'SocketException: unexpected details';
    await tester.pumpAndSettle();
    expect(find.textContaining('unexpected details'), findsNothing);
    expect(find.text('网络连接失败，请检查网络后重试'), findsOneWidget);
    await tester.pumpWidget(const SizedBox.shrink());
    gFFI.userModel.networkError.value = '';
  });

  testWidgets('增值服务刷新失败不会把旧结果误报为尚未开通', (tester) async {
    binding.options['access_token'] = 'old-token';
    gFFI.userModel.userName.value = 'kh1';
    final paths = <String>[];
    await http.runWithClient(() async {
      await ZhidieAddons.refresh();
      await mount(tester, const SingleChildScrollView(
          child: ZhidieAddonIntro(addon: ZhidieAddon.lan)));
      await tester.pumpAndSettle();
      await tester.ensureVisible(find.text('已开通？刷新'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('已开通？刷新'));
      await tester.pumpAndSettle();
    }, () => MockClient((request) async {
      paths.add(request.url.path);
      return paths.length == 1
          ? _jsonResponse({'staff': false, 'lan': false, 'agent': false})
          : _jsonResponse({}, 503);
    }));
    expect(paths, ['/zhidie/account/addons', '/zhidie/account/addons']);
    expect(find.text('无法查询开通状态，请检查网络后点刷新'), findsOneWidget);
    expect(find.textContaining('还没有开通'), findsNothing);
    await tester.pump(const Duration(seconds: 3));
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('重复在线状态不重建首页，变化时保留原排序规则', (tester) async {
    binding.options['access_token'] = 'old-token';
    gFFI.userModel.userName.value = 'kh1';
    final book = LegacyAb();
    book.peers.addAll([
      Peer.fromJson({'id': '10001', 'alias': 'A'}),
      Peer.fromJson({'id': '10002', 'alias': 'B'}),
    ]);
    gFFI.abModel.addressbooks[book.name()] = book;
    gFFI.abModel.currentName.value = book.name();
    await http.runWithClient(() async {
      await mount(tester, const ZhidieCloudPcPage());
      await tester.pumpAndSettle();
    }, () => MockClient((_) async => _jsonResponse({})));
    final shell = find.byType(ZhidieShell);
    final original = tester.widget(shell);
    Future<void> report(String onlines, String offlines) async {
      await platformFFI.tryHandle({'name': 'callback_query_onlines',
        'onlines': onlines, 'offlines': offlines});
      await tester.pump();
    }
    await report('10002', '10001');
    expect(find.text('在线'), findsOneWidget);
    expect(tester.getTopLeft(find.text('B').first).dy,
        lessThan(tester.getTopLeft(find.text('A')).dy));
    expect(tester.widget(shell), same(original));
    final status = tester.widget(find.text('在线'));
    await report('10002', '10001');
    expect(tester.widget(find.text('在线')), same(status));
    expect(tester.widget(shell), same(original));
    await tester.pumpWidget(const SizedBox.shrink());
    await gFFI.abModel.reset();
  });

  testWidgets('冷启动优先显示已缓存的当前共享簿，用户校验和目录发现同时进行', (tester) async {
    await gFFI.abModel.reset();
    binding.addressBookEnabled = true;
    binding.selectedBook = '共享目录';
    binding.releaseCurrentUser = Completer<void>();
    binding.releaseAuxiliary = Completer<void>();
    binding.options['access_token'] = 'old-token';
    binding.options['user_info'] = '{"name":"kh1"}';
    final shared = Ab(AbProfile('shared', binding.selectedBook, 'kh1', null, 1, null), false);
    gFFI.abModel.addressbooks[binding.selectedBook] = shared;
    gFFI.abModel.trySetCurrentToLast();
    gFFI.userModel.refreshCurrentUser(prioritizeCurrentAb: true);
    await tester.pump();
    expect(binding.paths, containsAll([
      '/api/currentUser', '/api/ab/shared/profiles', '/api/ab/peers',
    ]));
    expect(gFFI.abModel.current, same(shared));
    expect(gFFI.abModel.currentAbPeers.single.id, '10001');
    binding.releaseCurrentUser!.complete();
    binding.releaseAuxiliary!.complete();
    await tester.pump();
    await gFFI.abModel.reset();
  });

  testWidgets('搜索只更新匹配列表，清除后恢复全部云电脑', (tester) async {
    useCloudPc();
    gFFI.abModel.currentAbPeers.add(Peer.fromJson({'id': '10002', 'alias': 'Office'}));
    await http.runWithClient(() async {
      await mount(tester, const ZhidieCloudPcPage());
      await tester.pumpAndSettle();
    }, () => MockClient((_) async => _jsonResponse({})));
    await tester.tap(find.text('全部云电脑'));
    await tester.pumpAndSettle();
    final shell = tester.widget(find.byType(ZhidieShell));
    await tester.enterText(find.byType(TextField), ' OFFICE ');
    await tester.pumpAndSettle();
    expect(find.text('云电脑 1'), findsOneWidget);
    expect(find.text('Office'), findsNWidgets(2));
    expect(find.text('云电脑一'), findsOneWidget);
    expect(tester.widget(find.byType(ZhidieShell)), same(shell));
    await tester.tap(find.byTooltip('清除'));
    await tester.pumpAndSettle();
    expect(find.text('云电脑 2'), findsOneWidget);
    await tester.pumpWidget(const SizedBox.shrink());
    await gFFI.abModel.reset();
  });

  testWidgets('同账号增值信息和二维码不变时不重建首页，二维码变化时刷新', (tester) async {
    useCloudPc();
    var qr = 'AQI=';
    await http.runWithClient(() async {
      await mount(tester, const ZhidieCloudPcPage());
      await tester.pumpAndSettle();
      final shell = tester.widget(find.byType(ZhidieShell));
      expect(await ZhidieAddons.refresh(), isTrue);
      await tester.pump();
      expect(tester.widget(find.byType(ZhidieShell)), same(shell));
      qr = 'AQM=';
      expect(await ZhidieAddons.refresh(), isTrue);
      await tester.pump();
      expect(tester.widget(find.byType(ZhidieShell)), isNot(same(shell)));
    }, () => MockClient((_) async => _jsonResponse({
      'staff': false, 'agent': false, 'lan': false, 'contact': {'qr_png': qr},
    })));
    await tester.pumpWidget(const SizedBox.shrink());
    await gFFI.abModel.reset();
  });

  for (final success in [true, false]) {
    testWidgets('改密重登期间切换账号，旧请求${success ? '成功' : '失败'}时保留新会话', (tester) async {
      await openMenu(tester);
      await http.runWithClient(
        () => fill(tester, 'Replacement2', 'Replacement2'),
        () => MockClient((request) async {
          if (request.url.path == _passwordPath) return _jsonResponse({'ok': true});
          if (request.url.path != '/api/login') return _jsonResponse({});
          binding.options['access_token'] = 'switched-token';
          gFFI.userModel.userName.value = 'account-b';
          return success ? _jsonResponse({
            'type': 'access_token', 'access_token': 'old-relogin',
            'user': {'name': 'kh1'},
          }) : _jsonResponse({}, 403);
        }),
      );
      expect(binding.options['access_token'], 'switched-token');
      expect(find.text('account-b'), findsOneWidget);
      expect(find.textContaining('密码已修改'), findsNothing);
      expect(find.text('确认修改'), findsNothing);
      await tester.pumpWidget(const SizedBox.shrink());
    });
  }

  testWidgets('身份未确认和员工账号不查访问记录，确认客户身份后只查当前设备', (tester) async {
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(1250, 1200);
    addTearDown(tester.view.reset);
    useCloudPc();
    gFFI.abModel.currentAbPeers.single.platform = 'Windows';
    final role = Completer<http.Response>();
    bool? staff = false;
    await http.runWithClient(() async {
      await ZhidieAddons.refresh();
      binding.options['access_token'] = 'privacy-role';
      staff = null;
      await mount(tester, const ZhidieCloudPcPage());
      await tester.pumpAndSettle();
      await tester.tap(find.text('密钥与隐私'));
      await tester.pumpAndSettle();
      expect(find.text('正在加载账号信息…'), findsOneWidget);
      expect(find.text('扫描'), findsNothing);
      expect(binding.privacyLogs, isEmpty);

      role.complete(_jsonResponse({}, 503));
      await tester.pumpAndSettle();
      expect(find.text('正在加载账号信息…'), findsOneWidget);
      expect(binding.privacyLogs, isEmpty);

      staff = true;
      await tester.tap(find.text('密钥与隐私'));
      await tester.pumpAndSettle();
      expect(find.text('租期结束后，请在知迭被控端使用「清除用户数据」。'), findsOneWidget);
      expect(find.text('连接'), findsOneWidget);
      expect(binding.privacyLogs, isEmpty);

      staff = false;
      await ZhidieAddons.refresh();
      await tester.pumpAndSettle();
      expect(find.text('扫描'), findsWidgets);
      expect(binding.privacyLogs, ['10001']);
    }, () => MockClient((request) async {
      if (request.url.path != '/zhidie/account/addons') return _jsonResponse({});
      if (staff == null) return role.future;
      return _jsonResponse({'staff': staff});
    }));
    await tester.pumpWidget(const SizedBox.shrink());
    await gFFI.abModel.reset();
  }, skip: !Platform.isWindows);

  testWidgets('员工全部云电脑有设备及空列表均无购买提示，客户仍可联系客服', (tester) async {
    useCloudPc(tags: ['已到期']);
    gFFI.abModel.current.initialized = true;
    gFFI.abModel.abPullError.value = '';
    var staff = true;
    await http.runWithClient(() async {
      await mount(tester, const ZhidieCloudPcPage());
      await tester.pumpAndSettle();
      await tester.tap(find.text('全部云电脑'));
      await tester.pumpAndSettle();
      expect(find.text('云电脑 1'), findsOneWidget);
      expect(find.text('已到期'), findsWidgets);
      expect(find.text('需要更多云电脑？'), findsNothing);
      expect(find.text('加客服微信'), findsNothing);
      expect(find.textContaining('联系客服'), findsNothing);

      gFFI.abModel.currentAbPeers.clear();
      await tester.pumpAndSettle();
      expect(find.text('暂无可用的云电脑'), findsOneWidget);
      expect(find.textContaining('联系客服'), findsNothing);

      staff = false;
      await ZhidieAddons.refresh();
      await tester.pumpAndSettle();
      expect(find.text('需要更多云电脑？'), findsOneWidget);
      expect(find.text('联系客服开通云电脑'), findsOneWidget);
    }, () => MockClient((_) async => _jsonResponse({
      'staff': staff, 'contact': {'wechat': 'contact'},
    })));
    await tester.pumpWidget(const SizedBox.shrink());
    await gFFI.abModel.reset();
  });

  final dir = Platform.environment['ZHIDIE_SCREENSHOT_DIR'] ?? '';
  final font = dir.isEmpty ? null : _screenshotFont();
  testWidgets('桌面客户端浅色和深色截图', (tester) async {
    final platform = isMacOS ? TargetPlatform.macOS : TargetPlatform.windows;
    debugDefaultTargetPlatformOverride = platform;
    tester.view.physicalSize = const Size(1280, 800);
    tester.view.devicePixelRatio = 1;
    final originalLight = MyTheme.lightTheme;
    final originalDark = MyTheme.darkTheme;
    addTearDown(() {
      tester.view.reset();
      MyTheme.lightTheme = originalLight;
      MyTheme.darkTheme = originalDark;
      platformFFI.setBindingForTesting(binding);
      Get.delete<DesktopTabController>();
      Get.delete<RxBool>(tag: 'stop-service');
    });
    await tester.runAsync(() async {
      Directory(dir).createSync(recursive: true);
      Future<void> load(String family, File file) async {
        final loader = FontLoader(family);
        loader.addFont(Future.value(ByteData.sublistView(file.readAsBytesSync())));
        await loader.load();
      }
      await load('PingFang SC', font!);
      await load('Microsoft YaHei UI', font);
      await load('Roboto', font);
      await load('Tabbar', File('assets/tabbar.ttf'));
      // The Mac theme asks for the system UI font first; a test only knows the families it loads.
      if (isMacOS) await load('.AppleSystemUIFont', font);
      final sdk = Platform.environment['FLUTTER_ROOT'];
      final icons = File('$sdk/bin/cache/artifacts/material_fonts/materialicons-regular.otf');
      if (icons.existsSync()) await load('MaterialIcons', icons);
    });
    final fake = _ScreenshotBinding();
    platformFFI.setBindingForTesting(fake);
    Get.put(RxBool(false), tag: 'stop-service');
    Get.put(DesktopTabController(tabType: DesktopTabType.main));
    applyZhidieTheme();
    final key = GlobalKey();
    final book = LegacyAb();
    for (final (id, name, days) in [
      ('10001', '设计工作站', 30), ('10002', '开发环境', 2),
      ('10003', '测试机', -1), ('10004', '办公电脑', 14),
    ]) {
      final date = DateTime.now().add(Duration(days: days)).toIso8601String().split('T').first;
      book.peers.add(Peer.fromJson({'id': id, 'alias': name, 'platform': 'Windows', 'tags': ['到期:$date']}));
    }
    gFFI.abModel.addressbooks[book.name()] = book;
    gFFI.abModel.currentName.value = book.name();
    gFFI.abModel.abPullError.value = '';
    try {
      for (final (mode, theme) in [('light', MyTheme.lightTheme), ('dark', MyTheme.darkTheme)]) {
        Future<void> render(Widget body) async {
          await tester.pumpWidget(RepaintBoundary(key: key, child: MaterialApp(
            debugShowCheckedModeBanner: false, navigatorKey: globalKey,
            theme: theme.copyWith(platform: platform,
                textTheme: theme.textTheme.apply(fontFamily: 'PingFang SC')),
            home: Scaffold(body: Builder(builder: (context) =>
                isMacOS && (body is ZhidieCloudPcPage || body is DesktopSettingPage) ? Column(children: [
                  SizedBox(height: kDesktopRemoteTabBarHeight, child: zhidieTitleBar(
                      context, DesktopTabType.main, const SizedBox.expand())),
                  Expanded(child: body),
                ]) : body)),
          )));
          await tester.pumpAndSettle();
        }
        Future<void> capture(String page) async {
          await tester.pumpAndSettle();
          // Some upstream controls and icon buttons supply a bare TextStyle.
          for (final label in tester.renderObjectList<RenderParagraph>(find.byType(RichText))) {
            if (label.text.style?.fontFamily == null) {
              label.text = TextSpan(style: const TextStyle(fontFamily: 'PingFang SC'),
                  children: [label.text]);
            }
          }
          await tester.pump();
          await tester.runAsync(() async {
            final boundary = key.currentContext!.findRenderObject() as RenderRepaintBoundary;
            final image = await boundary.toImage();
            final png = await image.toByteData(format: ui.ImageByteFormat.png);
            image.dispose();
            File('$dir/${page}_$mode.png').writeAsBytesSync(png!.buffer.asUint8List());
          });
        }

        gFFI.recentPeersModel.peers = [
          Peer.fromJson({'id': '234567890', 'alias': '办公室', 'platform': 'Windows'}),
          Peer.fromJson({'id': '345678901', 'alias': '笔记本', 'platform': 'macOS'}),
        ];
        gFFI.serverModel.serverId.text = '123456789';
        gFFI.serverModel.serverPasswd.text = '123456';
        fake.updateStatus = '{"state":"idle","current_build":49}';
        await render(const ZhidieCloudPcPage(generalRemote: true));
        await tester.runAsync(() => precacheImage(
            const AssetImage('assets/zhidie_hero.png'), key.currentContext!));
        await tester.tap(find.text('登录'));
        await capture('login');
        await tester.pumpWidget(const SizedBox.shrink());
        fake.options['access_token'] = 'screenshot';
        gFFI.userModel.userName.value = '林晓';
        var staff = false;
        await http.runWithClient(() async {
          await render(const ZhidieCloudPcPage(generalRemote: true));
          await platformFFI.tryHandle({'name': 'callback_query_onlines',
              'onlines': '10001', 'offlines': '10002,10003,10004'});
          await capture('assistance');
          await tester.tap(find.text('最近连接'));
          await capture('recent');
          await tester.tap(find.text('全部云电脑'));
          await tester.pumpAndSettle();
          expect(find.text('在线'), findsOneWidget);
          expect(find.text('已到期'), findsWidgets);
          if (isMacOS) expect(find.text('云端智能体'), findsNothing);
          await capture('cloud');
          await tester.tap(find.text('设计工作站').first);
          await capture('detail');
          await tester.tap(find.text('测试机').first);
          await capture('expired');
          await tester.tap(find.text('虚拟局域网'));
          await capture('lan');
          Navigator.pop(globalKey.currentContext!);
          await tester.pumpAndSettle();
          await tester.tap(find.text('服务器直连'));
          await capture('servers');
          expect(find.text('虚拟局域网操作失败，请重试'), findsNothing);
          await tester.tap(find.text('密钥与隐私'));
          await capture('privacy');
          staff = true;
          await ZhidieAddons.refresh();
          await tester.tap(find.text('设计工作站').first);
          await tester.pumpAndSettle();
          await tester.tap(find.text('进入桌面 →'));
          await capture('confirm');
          await tester.tap(find.text('取消'));
          await tester.pumpAndSettle();
          fake.updateStatus = '{"state":"available","current_build":49,"build":50,'
              '"size_bytes":104857600,"notes":"软件更新"}';
          await tester.pump(const Duration(minutes: 1));
          await tester.pumpAndSettle();
          await tester.tap(find.textContaining('发现新版本').first);
          await capture('update');
          await tester.tap(find.text('稍后'));
          await tester.pumpAndSettle();
        }, () => MockClient((r) async => _jsonResponse(r.url.path == _grantPath
            ? {'code': 'consent_required'}
            : {'ids': [], 'lan': true, 'agent': true, 'staff': staff,
                'contact': {'wechat': 'contact'}})));
        await render(DesktopSettingPage(initialTabkey: SettingsTabKey.general));
        expect(find.text('检查更新'), findsOneWidget);
        expect(find.textContaining('当前版本'), findsOneWidget);
        await capture('settings');
        // Disposing the main sidebar after settings stops the shared update poller.
        await render(const ZhidieUpdateSidebar(child: SizedBox.shrink()));
        final files = gFFI.fileModel;
        final scope = Rx(MouseFocusScope.none);
        Widget pane(FileController controller) {
          final local = controller.isLocal;
          controller.directory.value = FileDirectory()
            ..path = local ? (isMacOS ? '/Users/lin' : r'C:\Users\lin') : r'D:\'
            ..entries = [
              for (final name in local ? ['文档', '图片', '下载'] : ['工作资料', '项目'])
                Entry()
                  ..entryType = 1
                  ..name = name
                  ..modifiedTime = 1700000000,
            ];
          return FileManagerView(controller, gFFI, scope);
        }
        await render(ZhidieFileTransferBody(model: files,
            local: pane(files.localController), remote: pane(files.remoteController),
            jobs: const SizedBox.shrink()));
        await capture('files');

        final toolbar = ToolbarState();
        final page = RemotePage(id: '10001', toolbarState: toolbar);
        final tabs = DesktopTabController(tabType: DesktopTabType.remoteScreen)
          ..add(TabInfo(key: page.id, label: page.id, page: page));
        page.zhidieChrome.ffi = FFI(null)
          ..id = page.id
          ..ffiModel.pi.isSet.value = true
          ..ffiModel.waitForFirstImage.value = false;
        await render(ZhidieRemoteWindow(tabs: tabs, onClose: () async => false,
            onTabMenu: (_, __, ___) {}, child: ZhidieRemoteChrome(
                controller: page.zhidieChrome, toolbarState: toolbar,
                child: Image.asset('assets/zhidie_hero.png', fit: BoxFit.cover))));
        await tester.tap(find.text('控制中心'));
        await capture('remote');
        expect(find.text('断开连接'), findsOneWidget);
        await tester.pumpWidget(const SizedBox.shrink());
        page.zhidieChrome.dispose();
        removeSharedStates(page.id);
        fake.options.clear();
        gFFI.userModel.userName.value = '';
      }
    } finally {
      debugDefaultTargetPlatformOverride = null;
    }
  }, skip: font == null);
}

import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/zhidie/zhidie_cloud_pc_page.dart';
import 'package:flutter_test/flutter_test.dart';

const _passwordPath = '/zhidie/account/password';
const _staffMessage = '员工请在客服台「我的知迭」里修改密码';

class _Binding extends Fake implements RustdeskImpl {
  final options = <String, String>{};
  final paths = <String>[];
  bool staff = false;

  @override
  String translate(
          {required String name, required String locale, dynamic hint}) =>
      name;

  @override
  String mainGetLocalOption({required String key, dynamic hint}) =>
      key == kOptionEnableFlutterHttpOnRust ? 'Y' : options[key] ?? '';

  @override
  Future<void> mainSetLocalOption(
      {required String key, required String value, dynamic hint}) async {
    options[key] = value;
  }

  @override
  String getLocalFlutterOption({required String k, dynamic hint}) => '';

  @override
  bool isDisableAb({dynamic hint}) => true;

  @override
  bool isDisableGroupPanel({dynamic hint}) => true;

  @override
  bool isDisableAccount({dynamic hint}) => false;

  @override
  bool isDisableSettings({dynamic hint}) => true;

  @override
  bool isIncomingOnly({dynamic hint}) => false;

  @override
  bool mainIsInstalled({dynamic hint}) => true;

  @override
  String mainZhidieBridgeTokens({dynamic hint}) => '[]';

  @override
  Future<String> mainGetMyId({dynamic hint}) async => '123';

  @override
  Future<String> mainGetUuid({dynamic hint}) async => 'device-uuid';

  @override
  String mainGetLoginDeviceInfo({dynamic hint}) => '{}';

  @override
  Future<String> mainGetApiServer({dynamic hint}) async =>
      'https://example.com';

  @override
  Future<void> mainHttpRequest(
      {required String url,
      required String method,
      String? body,
      required String header,
      dynamic hint}) async {
    final path = Uri.parse(url).path;
    paths.add(path);
    expect(method, 'post');
    final submitted = jsonDecode(body!);
    if (path == _passwordPath) {
      expect(jsonDecode(header)['Authorization'], 'Bearer old-token');
      expect(submitted,
          {'old_password': 'Original1', 'new_password': 'Replacement2'});
    } else {
      expect(path, '/api/login');
      expect(submitted['username'], 'kh1');
      expect(submitted['password'], 'Replacement2');
    }
  }

  @override
  Future<String?> mainGetHttpStatus({required String url, dynamic hint}) async {
    final changing = Uri.parse(url).path == _passwordPath;
    final data = changing
        ? staff
            ? {'error': _staffMessage}
            : {'ok': true}
        : {
            'type': 'access_token',
            'access_token': 'new-token',
            'user': {'name': 'kh1'}
          };
    return jsonEncode({
      'status_code': changing && staff ? 403 : 200,
      'headers': {'content-type': 'application/json; charset=utf-8'},
      'body': jsonEncode(data),
    });
  }
}

void main() {
  final binding = _Binding();
  setUpAll(() async {
    isTest = true;
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
  });

  Future<void> openMenu(WidgetTester tester, {String username = 'kh1'}) async {
    binding.options['access_token'] = 'old-token';
    binding.paths.clear();
    gFFI.userModel.userName.value = username;
    gFFI.abModel.abPullError.value = '列表暂不可用';
    await tester.pumpWidget(MaterialApp(
      navigatorKey: globalKey,
      theme: ThemeData(extensions: [ColorThemeExtension.light]),
      home: const Scaffold(body: ZhidieCloudPcPage()),
    ));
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

  testWidgets('从账号菜单打开改密，校验密码并用新密码重新登录', (tester) async {
    binding.staff = false;
    await openMenu(tester);
    expect(find.textContaining('8–64 位'), findsOneWidget);
    for (final invalid in ['short1', 'lettersOnly', '12345678', 'a1' * 33]) {
      await fill(tester, invalid, invalid);
      expect(find.text('新密码须为 8–64 位，并至少包含一个字母和一个数字'), findsOneWidget);
    }
    await fill(tester, 'Original1', 'Original1');
    expect(find.text('新密码不能与原密码相同'), findsOneWidget);
    await fill(tester, 'Replacement2', 'Different3');
    expect(find.text('两次输入的新密码不一致'), findsOneWidget);
    expect(binding.paths, isEmpty);

    await fill(tester, 'Replacement2', 'Replacement2');
    expect(binding.paths, [_passwordPath, '/api/login']);
    expect(binding.options['access_token'], 'new-token');
    expect(find.text('密码已修改'), findsOneWidget);
    await tester.pump(const Duration(seconds: 3));
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('员工从同一菜单进入并看到平台的拒绝提示', (tester) async {
    binding.staff = true;
    await openMenu(tester, username: 'agent1');
    await fill(tester, 'Replacement2', 'Replacement2');
    expect(find.text(_staffMessage), findsOneWidget);
    expect(binding.paths, [_passwordPath]);
    expect(binding.options['access_token'], 'old-token');
    await tester.pumpWidget(const SizedBox.shrink());
  });
}

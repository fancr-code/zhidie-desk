import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:http/http.dart' as http;

import '../common.dart';
import '../common/hbbs/hbbs.dart';
import '../models/platform_model.dart';
import '../models/user_model.dart';
import 'zhidie_addon_intro.dart';
import 'zhidie_api.dart';
import 'zhidie_dialog_style.dart';
import 'zhidie_error.dart';

const zhidiePasswordChangeRequiredCode = 'password_change_required';
ValueNotifier<bool>? _passwordDialogRequired;
({String? token, Future<bool> result})? _checkingPassword;

Future<void> zhidieChangeAccountPassword(BuildContext context,
    {bool required = false}) async {
  final active = _passwordDialogRequired;
  if (active != null) {
    if (required) active.value = true;
    return;
  }
  final requirement = ValueNotifier(required);
  _passwordDialogRequired = requirement;
  try {
    await showDialog<void>(
      context: context,
      barrierDismissible: false,
      barrierColor: zhidieDialogBarrierColor(Colors.black54, context),
      builder: (_) => _PasswordDialog(
          username: gFFI.userModel.userName.value, requirement: requirement),
    );
  } finally {
    _passwordDialogRequired = null;
    requirement.dispose();
  }
}

Future<bool> zhidieCheckPasswordChange(BuildContext context) async {
  final headers = getHttpHeaders();
  final token = headers['Authorization'];
  if (token == 'Bearer ') return false;
  final pending = _checkingPassword;
  if (pending != null && pending.token == token) return pending.result;
  final result = _checkPasswordChange(context, headers, token);
  _checkingPassword = (token: token, result: result);
  try {
    return await result;
  } finally {
    if (_checkingPassword?.result == result) _checkingPassword = null;
  }
}

Future<bool> zhidieAccountBlocksConnection() async {
  if (_passwordDialogRequired?.value == true) return true;
  final pending = _checkingPassword;
  return pending != null && pending.token == getHttpHeaders()['Authorization'] &&
      await pending.result;
}

Future<bool> _checkPasswordChange(BuildContext context,
    Map<String, String> headers, String? token) async {
  try {
    final response =
        await _accountHttps('GET', '/zhidie/account/state', headers: headers);
    if (response.statusCode != 200) return false;
    final state = jsonDecode(decode_http_response(response));
    final dialogContext = context.mounted ? context : globalKey.currentContext;
    if (state is Map &&
        state[zhidiePasswordChangeRequiredCode] == true &&
        dialogContext != null && dialogContext.mounted &&
        getHttpHeaders()['Authorization'] == token) {
      unawaited(zhidieChangeAccountPassword(dialogContext, required: true));
      return true;
    }
  } catch (_) {
    // The connection endpoints also enforce the requirement.
  }
  return false;
}

/// Account endpoints on the 知迭 platform, over verified HTTPS.
Future<http.Response> zhidieAccountHttps(String method, String path,
        {Map<String, String>? headers}) =>
    _accountHttps(method, path, headers: headers);

Future<http.Response> _accountHttps(String method, String path,
    {Map<String, String>? headers, Map<String, dynamic>? body}) async {
  final api = Uri.parse(await bind.mainGetApiServer());
  if (api.scheme != 'https' ||
      api.host.isEmpty ||
      api.userInfo.isNotEmpty ||
      api.hasQuery ||
      api.hasFragment) {
    throw StateError('知迭账号服务要求 HTTPS');
  }
  final basePath = api.path.replaceFirst(RegExp(r'/+$'), '');
  final uri = api.replace(path: '$basePath$path');
  final request = http.Request(method, uri)..followRedirects = false;
  if (headers != null) request.headers.addAll(headers);
  final encoded = body == null ? null : jsonEncode(body);
  if (encoded != null) {
    request.headers['Content-Type'] = 'application/json';
    request.bodyBytes = utf8.encode(encoded);
  }
  final response = await zhidieTryApiRequest(uri, method,
      headers: request.headers, body: encoded, timeoutSecs: 30);
  if (response != null) return response;
  // The default Dart client verifies TLS. Rust's general HTTP bridge can retry
  // with certificate verification disabled, so account changes bypass it.
  final client = http.Client();
  try {
    return await client
        .send(request)
        .then(http.Response.fromStream)
        .timeout(const Duration(seconds: 30));
  } finally {
    client.close();
  }
}

class _PasswordDialog extends StatefulWidget {
  const _PasswordDialog({required this.username, required this.requirement});

  final String username;
  final ValueNotifier<bool> requirement;

  @override
  State<_PasswordDialog> createState() => _PasswordDialogState();
}

class _PasswordDialogState extends State<_PasswordDialog> {
  static const _rule = '新密码须为 8–32 位，并至少包含一个字母和一个数字';
  static final _letter = RegExp(r'\p{L}', unicode: true);
  static final _digit = RegExp(r'\p{Nd}', unicode: true);

  final _old = TextEditingController();
  final _new = TextEditingController();
  final _confirm = TextEditingController();
  bool _submitting = false;
  String? _error;

  @override
  void dispose() {
    _old.dispose();
    _new.dispose();
    _confirm.dispose();
    super.dispose();
  }

  String? _validate(String oldPassword, String newPassword) {
    if (oldPassword.isEmpty) return '请输入原密码';
    final length = newPassword.runes.length;
    if (length < 8 ||
        length > 32 ||
        !_letter.hasMatch(newPassword) ||
        !_digit.hasMatch(newPassword)) return _rule;
    if (newPassword == oldPassword) return '新密码不能与原密码相同';
    if (newPassword != _confirm.text) return '两次输入的新密码不一致';
    return null;
  }

  Future<void> _submit() async {
    if (_submitting) return;
    final oldPassword = _old.text;
    final newPassword = _new.text;
    final validation = _validate(oldPassword, newPassword);
    if (validation != null) {
      setState(() => _error = validation);
      return;
    }
    setState(() {
      _submitting = true;
      _error = null;
    });
    final username = widget.username;
    final original = bind.mainGetLocalOption(key: 'access_token');
    bool current(String name, String token) => mounted &&
        gFFI.userModel.userName.value == name &&
        bind.mainGetLocalOption(key: 'access_token') == token;
    bool originalSession() => current(username, original);
    if (!originalSession()) {
      _dismiss();
      return;
    }
    final error = await _changePassword(oldPassword, newPassword);
    if (!originalSession()) {
      _dismiss();
      return;
    }
    if (error != null) {
      setState(() {
        _submitting = false;
        _error = error;
      });
      return;
    }

    final token = await _signInAgain(newPassword, originalSession);
    if (!current(username, token ?? original)) {
      _dismiss();
      return;
    }
    if (token == null) {
      await gFFI.userModel.reset(resetOther: true);
    } else {
      ZhidieAddons.refreshAfterLogin();
      await UserModel.updateOtherModels();
    }
    _dismiss();
    if (token == null ? current('', '') : current(username, token)) {
      showToast(token == null ? '密码已修改，请用新密码重新登录' : '密码已修改');
    }
  }

  void _dismiss() {
    if (mounted && ModalRoute.of(context)?.isCurrent == true) {
      Navigator.of(context).pop();
    }
  }

  Future<String?> _changePassword(
      String oldPassword, String newPassword) async {
    const fallback = '暂时无法修改密码，请稍后再试';
    try {
      final response = await _accountHttps('POST', '/zhidie/account/password',
          headers: getHttpHeaders(),
          body: {
            'old_password': oldPassword,
            'new_password': newPassword,
          });
      final data = jsonDecode(decode_http_response(response));
      if (data is Map) {
        if (response.statusCode == 200 && data['ok'] == true) return null;
        final message = data['error'];
        return switch (message is String ? message.trim().toLowerCase() : '') {
          '员工请在客服台「我的知迭」里修改密码' => '员工请在客服台「我的知迭」里修改密码',
          '原密码错误' || '原密码不正确' || 'wrong password' || 'invalid password' ||
          'incorrect password' || 'incorrect old password' || 'invalid old password' =>
            '原密码不正确，请重新输入',
          _ => zhidieError(message, fallback: fallback),
        };
      }
    } catch (_) {
      return fallback;
    }
    return fallback;
  }

  Future<String?> _signInAgain(String password, bool Function() current) async {
    try {
      final request = LoginRequest(
        username: widget.username,
        password: password,
        id: await bind.mainGetMyId(),
        uuid: await bind.mainGetUuid(),
        autoLogin: true,
        type: HttpType.kAuthReqTypeAccount,
      );
      if (!current()) return null;
      final reply =
          await _accountHttps('POST', '/api/login', body: request.toJson());
      if (reply.statusCode != 200 || !current()) return null;
      final data = jsonDecode(decode_http_response(reply));
      if (data is! Map<String, dynamic> || data['error'] != null) return null;
      final response = gFFI.userModel.getLoginResponseFromAuthBody(data);
      final token = response.access_token;
      if (response.type != HttpType.kAuthResTypeToken ||
          token == null ||
          token.isEmpty || !current()) {
        return null;
      }
      await bind.mainSetLocalOption(key: 'access_token', value: token);
      return token;
    } catch (_) {
      return null;
    }
  }

  Future<void> _signOut() async {
    if (_submitting) return;
    setState(() => _submitting = true);
    await gFFI.userModel.reset(resetOther: true);
    if (mounted) Navigator.of(context).pop();
  }

  Widget _passwordField(String label, TextEditingController controller) =>
      TextField(
        controller: controller,
        enabled: !_submitting,
        obscureText: true,
        autocorrect: false,
        enableSuggestions: false,
        decoration: InputDecoration(labelText: label),
      );

  @override
  Widget build(BuildContext context) => ValueListenableBuilder<bool>(
        valueListenable: widget.requirement,
        builder: (context, isRequired, _) => _buildDialog(context, isRequired),
      );

  Widget _buildDialog(BuildContext context, bool isRequired) {
    final close =
        _submitting || isRequired ? null : () => Navigator.of(context).pop();
    final submit = _submitting ? null : _submit;
    return PopScope(
      canPop: !_submitting && !isRequired,
      child: CustomAlertDialog(
        title: const Text('修改密码'),
        contentBoxConstraints: const BoxConstraints.tightFor(width: 320),
        onCancel: close,
        onSubmit: submit,
        content: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            if (isRequired) ...[
              const Text('这是客服发给你的初始密码，为了账号安全，请先改成只有你知道的密码。'),
              const SizedBox(height: 12),
            ],
            _passwordField('原密码', _old),
            const SizedBox(height: 8),
            _passwordField('新密码', _new),
            const SizedBox(height: 8),
            _passwordField('确认新密码', _confirm),
            const SizedBox(height: 12),
            Text('$_rule，且不能与原密码相同。',
                style: Theme.of(context).textTheme.bodySmall),
            if (_error != null) ...[
              const SizedBox(height: 8),
              Text(_error!,
                  style: TextStyle(color: Theme.of(context).colorScheme.error)),
            ],
            if (_submitting) ...[
              const SizedBox(height: 12),
              const LinearProgressIndicator(),
            ],
          ],
        ),
        actions: [
          dialogButton(isRequired ? '退出登录' : '取消',
              onPressed: isRequired ? (_submitting ? null : _signOut) : close,
              isOutline: true),
          dialogButton('确认修改', onPressed: submit),
        ],
      ),
    );
  }
}

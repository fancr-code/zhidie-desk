import 'dart:convert';

import 'package:flutter/material.dart';

import '../common.dart';
import '../common/hbbs/hbbs.dart';
import '../models/platform_model.dart';
import '../models/user_model.dart';
import '../utils/http_service.dart' as http;
import 'zhidie_dialog_style.dart';

Future<void> zhidieChangeAccountPassword(BuildContext context) =>
    showDialog<void>(
      context: context,
      barrierDismissible: false,
      barrierColor: zhidieDialogBarrierColor(Colors.black54),
      builder: (_) => _PasswordDialog(username: gFFI.userModel.userName.value),
    );

class _PasswordDialog extends StatefulWidget {
  const _PasswordDialog({required this.username});

  final String username;

  @override
  State<_PasswordDialog> createState() => _PasswordDialogState();
}

class _PasswordDialogState extends State<_PasswordDialog> {
  static const _rule = '新密码须为 8–64 位，并至少包含一个字母和一个数字';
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
        length > 64 ||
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
    final error = await _changePassword(oldPassword, newPassword);
    if (!mounted) return;
    if (error != null) {
      setState(() {
        _submitting = false;
        _error = error;
      });
      return;
    }

    final signedIn = await _signInAgain(newPassword);
    if (!signedIn) await gFFI.userModel.reset(resetOther: true);
    if (!mounted) return;
    Navigator.of(context).pop();
    showToast(signedIn ? '密码已修改' : '密码已修改，请用新密码重新登录');
  }

  Future<String?> _changePassword(
      String oldPassword, String newPassword) async {
    const fallback = '暂时无法修改密码，请稍后再试';
    try {
      final api = await bind.mainGetApiServer();
      final response = await http.post(
          Uri.parse('$api/zhidie/account/password'),
          headers: {...getHttpHeaders(), 'Content-Type': 'application/json'},
          body: jsonEncode({
            'old_password': oldPassword,
            'new_password': newPassword,
          }));
      final data = jsonDecode(decode_http_response(response));
      if (data is Map) {
        if (response.statusCode == 200 && data['ok'] == true) return null;
        final message = data['error'];
        if (message is String && message.isNotEmpty) return message;
      }
    } catch (_) {
      return fallback;
    }
    return fallback;
  }

  Future<bool> _signInAgain(String password) async {
    try {
      final response = await gFFI.userModel.login(LoginRequest(
        username: widget.username,
        password: password,
        id: await bind.mainGetMyId(),
        uuid: await bind.mainGetUuid(),
        autoLogin: true,
        type: HttpType.kAuthReqTypeAccount,
      ));
      final token = response.access_token;
      if (response.type != HttpType.kAuthResTypeToken ||
          token == null ||
          token.isEmpty) {
        return false;
      }
      await bind.mainSetLocalOption(key: 'access_token', value: token);
    } catch (_) {
      return false;
    }
    await UserModel.updateOtherModels();
    return true;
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
  Widget build(BuildContext context) {
    final close = _submitting ? null : () => Navigator.of(context).pop();
    final submit = _submitting ? null : _submit;
    return PopScope(
      canPop: !_submitting,
      child: CustomAlertDialog(
        title: const Text('修改密码'),
        contentBoxConstraints: const BoxConstraints.tightFor(width: 320),
        onCancel: close,
        onSubmit: submit,
        content: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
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
          dialogButton('取消', onPressed: close, isOutline: true),
          dialogButton('确认修改', onPressed: submit),
        ],
      ),
    );
  }
}

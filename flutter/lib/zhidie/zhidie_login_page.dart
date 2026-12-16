import 'dart:convert';

import 'package:flutter/material.dart';

import '../common.dart';
import '../common/hbbs/hbbs.dart';
import '../common/widgets/login.dart';
import '../models/platform_model.dart';
import '../models/user_model.dart';
import 'zhidie_account_password.dart';
import 'zhidie_addon_intro.dart';
import 'zhidie_install.dart';
import 'zhidie_theme.dart';
import 'zhidie_glass.dart';

/// Full-window account login. Reuses UserModel.login and the upstream
/// verification code dialog; the token is kept like the upstream login dialog
/// does, so the next start logs in automatically.
class ZhidieLoginPage extends StatefulWidget {
  final VoidCallback? onUseAsHost;
  final bool embedded;
  const ZhidieLoginPage({Key? key, this.onUseAsHost, this.embedded = false})
      : super(key: key);

  @override
  State<ZhidieLoginPage> createState() => _ZhidieLoginPageState();
}

class _ZhidieLoginPageState extends State<ZhidieLoginPage> {
  late final TextEditingController _username = TextEditingController(
      text: (UserModel.getLocalUserInfo()?['name'] ?? '').toString());
  final TextEditingController _password = TextEditingController();
  final FocusNode _userFocus = FocusNode();
  final FocusNode _passFocus = FocusNode();
  bool _inProgress = false;
  bool _obscure = true;
  String? _error;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      if (_username.text.isEmpty) {
        _userFocus.requestFocus();
      } else {
        _passFocus.requestFocus();
      }
    });
  }

  @override
  void dispose() {
    _username.dispose();
    _password.dispose();
    _userFocus.dispose();
    _passFocus.dispose();
    super.dispose();
  }

  Future<void> _login() async {
    if (_inProgress) return;
    final username = _username.text.trim();
    final password = _password.text;
    if (username.isEmpty) {
      setState(() => _error = '请输入账号');
      _userFocus.requestFocus();
      return;
    }
    if (password.isEmpty) {
      setState(() => _error = '请输入密码');
      _passFocus.requestFocus();
      return;
    }
    setState(() {
      _inProgress = true;
      _error = null;
    });
    String? error;
    try {
      final resp = await gFFI.userModel.login(LoginRequest(
          username: username,
          password: password,
          id: await bind.mainGetMyId(),
          uuid: await bind.mainGetUuid(),
          autoLogin: true,
          type: HttpType.kAuthReqTypeAccount));
      error = await _handleLoginResponse(resp);
    } on RequestException catch (e) {
      error = _describeServerError(e);
    } catch (e) {
      debugPrint('zhidie login failed: $e');
      error = '无法连接登录服务器，请检查网络后重试';
    }
    // On success the gate has already replaced this page.
    if (!mounted) return;
    setState(() {
      _inProgress = false;
      _error = error;
    });
  }

  /// Returns an error message, or null when logged in or the user cancelled.
  Future<String?> _handleLoginResponse(LoginResponse resp) async {
    switch (resp.type) {
      case HttpType.kAuthResTypeToken:
        if (resp.access_token != null) {
          await bind.mainSetLocalOption(
              key: 'access_token', value: resp.access_token!);
          await bind.mainSetLocalOption(
              key: 'user_info', value: jsonEncode(resp.user ?? {}));
          await _loadAccount();
          return null;
        }
        break;
      case HttpType.kAuthResTypeEmailCheck:
        final bool isEmailVerification;
        if (resp.tfa_type == null ||
            resp.tfa_type == HttpType.kAuthResTypeEmailCheck) {
          isEmailVerification = true;
        } else if (resp.tfa_type == HttpType.kAuthResTypeTfaCheck) {
          isEmailVerification = false;
        } else {
          return '登录失败：服务器要求的验证方式不受支持';
        }
        if (mounted) setState(() => _inProgress = false);
        final res = await verificationCodeDialog(
            resp.user, resp.secret, isEmailVerification);
        if (res == true) {
          await _loadAccount();
        }
        return null;
      default:
        break;
    }
    return '登录失败：服务器返回的数据异常，请稍后重试';
  }

  Future<void> _checkPasswordChange() async {
    final context = globalKey.currentContext;
    if (context != null) await zhidieCheckPasswordChange(context);
  }

  Future<void> _loadAccount() {
    ZhidieAddons.refreshAfterLogin();
    return Future.wait([
      _checkPasswordChange(),
      UserModel.updateOtherModels(prioritizeCurrentAb: true),
    ]);
  }

  String _describeServerError(RequestException e) {
    final cause = e.cause.trim();
    if (cause.isEmpty) {
      return '登录失败（错误码 ${e.statusCode}），请稍后重试';
    }
    if (RegExp(r'[一-龥]').hasMatch(cause)) {
      return cause;
    }
    final lower = cause.toLowerCase();
    if (lower.contains('password') ||
        lower.contains('credential') ||
        lower.contains('not found') ||
        lower.contains('not exist')) {
      return '账号或密码错误';
    }
    if (lower.contains('disabled') || lower.contains('forbidden')) {
      return '账号已被停用，请联系客服';
    }
    if (lower.contains('too many') || lower.contains('captcha')) {
      return '尝试次数过多，请稍后再试';
    }
    return '登录失败：${translate(cause)}';
  }

  @override
  Widget build(BuildContext context) {
    if (macStyle(context) != null) {
      return Center(child: SingleChildScrollView(
        padding: const EdgeInsets.all(28),
        child: SizedBox(width: 316, child: _buildCard(context, false)),
      ));
    }
    if (widget.embedded) {
      return Center(child: SingleChildScrollView(
        padding: const EdgeInsets.all(26),
        child: SizedBox(width: 420, child: _buildCard(context, false)),
      ));
    }
    return ZhidieBackdrop(
      child: Column(children: [
        const ZhidieInstallBanner(),
        Expanded(child: LayoutBuilder(builder: (context, constraints) {
        final wide = constraints.maxWidth >= 760;
        final card = _buildCard(context, wide);
        return Center(
          child: SingleChildScrollView(
            padding: const EdgeInsets.symmetric(vertical: 24, horizontal: 16),
            child: wide
                ? ConstrainedBox(
                    constraints: const BoxConstraints(maxWidth: 880),
                    child: SizedBox(
                      height: 480,
                      child: Row(
                        crossAxisAlignment: CrossAxisAlignment.stretch,
                        children: [
                          Expanded(child: _buildBrandPanel(wide: true)),
                          const SizedBox(width: 20),
                          Expanded(child: card),
                        ],
                      ),
                    ),
                  )
                : SizedBox(width: 400, child: Column(
                    mainAxisSize: MainAxisSize.min,
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      SizedBox(height: 180, child: _buildBrandPanel(wide: false)),
                      const SizedBox(height: 16),
                      card,
                    ],
                  )),
          ),
        );
        })),
      ]),
    );
  }

  Widget _buildBrandPanel({required bool wide}) {
    return ZhidieFrost(radius: 20, child: ClipRRect(
      borderRadius: BorderRadius.circular(20),
      child: Stack(fit: StackFit.expand, children: [
        Image.asset('assets/zhidie_hero.png', fit: BoxFit.cover),
        ColoredBox(color: ZhidieColors.isDark(context)
            ? ZhidieColors.darkWallpaperTint : ZhidieColors.ink.withOpacity(0.12)),
        Padding(
          padding: EdgeInsets.symmetric(horizontal: wide ? 32 : 24,
              vertical: wide ? 32 : 16),
          child: Column(
        mainAxisAlignment: MainAxisAlignment.center,
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          ZhidieLogo(size: wide ? 72 : 40),
          SizedBox(height: wide ? 24 : 10),
          Text(
            '知迭云电脑',
            style: TextStyle(fontSize: wide ? 28 : 24,
                fontWeight: FontWeight.w600, color: Colors.white),
          ),
          const SizedBox(height: 8),
          Text(
            '随时随地，连接你的云电脑',
            maxLines: 2,
            style: TextStyle(fontSize: wide ? 14 : 13, color: Colors.white),
          ),
        ],
          ),
        ),
      ]),
    ));
  }

  Widget _buildCard(BuildContext context, bool constraintsWide) {
    final mac = macStyle(context);
    final embedded = widget.embedded || mac != null;
    final caption = embedded ? ZhidieColors.caption(context) : ZhidieColors.subText(context);
    final errorColor = embedded ? ZhidieColors.dangerText(context) : Theme.of(context).colorScheme.error;
    final fill = mac == null && embedded && ZhidieColors.isDark(context)
        ? ZhidieColors.darkInput : null;
    final form = Column(
        mainAxisSize: MainAxisSize.min,
        mainAxisAlignment: MainAxisAlignment.center,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          if (embedded) ...[
            Center(child: ZhidieLogo(size: mac == null ? 48 : 66)),
            const SizedBox(height: 16),
          ],
          Text(
            '欢迎登录',
            textAlign: embedded ? TextAlign.center : TextAlign.start,
            style: TextStyle(
              fontSize: 22,
              fontWeight: FontWeight.w600,
              color: ZhidieColors.text(context),
            ),
          ),
          const SizedBox(height: 6),
          Text(
            '登录后即可查看并连接你的云电脑',
            textAlign: embedded ? TextAlign.center : TextAlign.start,
            style: TextStyle(fontSize: 13, color: caption),
          ),
          const SizedBox(height: 28),
          TextField(
            controller: _username,
            focusNode: _userFocus,
            enabled: !_inProgress,
            textInputAction: TextInputAction.next,
            onChanged: (_) {
              if (_error != null) setState(() => _error = null);
            },
            onSubmitted: (_) => _passFocus.requestFocus(),
            decoration: InputDecoration(
              hintText: '账号',
              fillColor: fill,
              prefixIconConstraints: mac == null ? null : ZhidieMacStyle.inputIcon,
              suffixIconConstraints: mac == null ? null : ZhidieMacStyle.inputIcon,
              prefixIcon: const Icon(Icons.person_outline),
              contentPadding: mac == null
                  ? const EdgeInsets.symmetric(horizontal: 12, vertical: 14) : null,
            ),
          ),
          SizedBox(height: mac == null ? 14 : 9),
          TextField(
            controller: _password,
            focusNode: _passFocus,
            enabled: !_inProgress,
            obscureText: _obscure,
            onChanged: (_) {
              if (_error != null) setState(() => _error = null);
            },
            onSubmitted: (_) => _login(),
            decoration: InputDecoration(
              hintText: '密码',
              fillColor: fill,
              prefixIconConstraints: mac == null ? null : ZhidieMacStyle.inputIcon,
              suffixIconConstraints: mac == null ? null : ZhidieMacStyle.inputIcon,
              prefixIcon: const Icon(Icons.lock_outline),
              contentPadding: mac == null
                  ? const EdgeInsets.symmetric(horizontal: 12, vertical: 14) : null,
              suffixIcon: IconButton(
                tooltip: _obscure ? '显示密码' : '隐藏密码',
                icon: Icon(_obscure
                    ? Icons.visibility_off_outlined
                    : Icons.visibility_outlined),
                onPressed: () => setState(() => _obscure = !_obscure),
              ),
            ),
          ),
          const SizedBox(height: 10),
          ConstrainedBox(
            constraints: BoxConstraints(minHeight: 22, maxHeight: embedded ? double.infinity : 22),
            child: _error == null
                ? Text(
                    '登录状态将保存在本机，下次打开自动登录',
                    maxLines: embedded ? 2 : 1,
                    overflow: TextOverflow.ellipsis,
                    textAlign: mac == null ? null : TextAlign.center,
                    style: TextStyle(fontSize: embedded && mac == null ? 13 : 12, color: caption),
                  )
                : Row(
                    children: [
                      Icon(Icons.error_outline, size: 16, color: errorColor),
                      const SizedBox(width: 6),
                      Expanded(
                        child: Text(
                          _error!,
                          maxLines: embedded ? 3 : null,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(fontSize: 13, color: errorColor),
                        ),
                      ),
                    ],
                  ),
          ),
          const SizedBox(height: 14),
          SizedBox(
            height: mac == null ? 44 : 32,
            child: ElevatedButton(
              onPressed: _inProgress ? null : _login,
              style: mac != null ? null : ElevatedButton.styleFrom(
                backgroundColor: Colors.transparent,
                foregroundColor: Colors.white,
                elevation: 0,
                shape: RoundedRectangleBorder(
                  borderRadius: BorderRadius.circular(10),
                ),
              ),
              child: _inProgress
                  ? const SizedBox(
                      width: 20,
                      height: 20,
                      child: CircularProgressIndicator(
                          strokeWidth: 2, color: Colors.white),
                    )
                  : mac != null ? const Text('登录') : const Text('登 录',
                      style:
                          TextStyle(fontSize: 16, fontWeight: FontWeight.w600)),
            ),
          ),
          if (!widget.embedded) ...[
          const SizedBox(height: 24),
          Center(
            child: TextButton(
              onPressed: _inProgress ? null : widget.onUseAsHost,
              style: TextButton.styleFrom(
                foregroundColor: ZhidieColors.subText(context),
              ),
              child: const Text(
                '作为被控端使用（显示本机 ID 和密码）',
                style: TextStyle(fontSize: 12),
              ),
            ),
          ),
          ],
        ],
      );
    if (mac != null) return form;
    return ZhidieFrost(radius: 20, child: Padding(
      padding: embedded ? const EdgeInsets.all(32) :
          EdgeInsets.fromLTRB(constraintsWide ? 32 : 24, 32, constraintsWide ? 32 : 24, 20),
      child: form,
    ));
  }
}

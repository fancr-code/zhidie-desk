import 'dart:convert';

import 'package:flutter/material.dart';

import '../common.dart';
import '../common/hbbs/hbbs.dart';
import '../common/widgets/login.dart';
import '../models/platform_model.dart';
import '../models/user_model.dart';
import 'zhidie_install.dart';
import 'zhidie_theme.dart';

/// Full-window account login. Reuses UserModel.login and the upstream
/// verification code dialog; the token is kept like the upstream login dialog
/// does, so the next start logs in automatically.
class ZhidieLoginPage extends StatefulWidget {
  final VoidCallback onUseAsHost;
  const ZhidieLoginPage({Key? key, required this.onUseAsHost})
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
          await UserModel.updateOtherModels();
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
          await UserModel.updateOtherModels();
        }
        return null;
      default:
        break;
    }
    return '登录失败：服务器返回的数据异常，请稍后重试';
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
    final dark = ZhidieColors.isDark(context);
    return Container(
      decoration: BoxDecoration(
        gradient: LinearGradient(
          begin: Alignment.topLeft,
          end: Alignment.bottomRight,
          colors: dark
              ? const [ZhidieColors.nightBlue, Color(0xFF102A5C)]
              : const [ZhidieColors.lightBackground, ZhidieColors.tealMist],
        ),
      ),
      child: Column(children: [
        const ZhidieInstallBanner(),
        Expanded(child: LayoutBuilder(builder: (context, constraints) {
        final wide = constraints.maxWidth >= 760 && constraints.maxHeight >= 540;
        final card = _buildCard(context, wide);
        return Center(
          child: SingleChildScrollView(
            padding: const EdgeInsets.symmetric(vertical: 24, horizontal: 16),
            child: wide
                ? ConstrainedBox(
                    constraints: const BoxConstraints(maxWidth: 820),
                    child: SizedBox(
                      height: 480,
                      child: Row(
                        crossAxisAlignment: CrossAxisAlignment.stretch,
                        children: [
                          Expanded(child: _buildBrandPanel(context)),
                          SizedBox(width: 400, child: card),
                        ],
                      ),
                    ),
                  )
                : SizedBox(width: 400, child: card),
          ),
        );
        })),
      ]),
    );
  }

  Widget _buildBrandPanel(BuildContext context) {
    return Container(
      padding: const EdgeInsets.all(36),
      decoration: const BoxDecoration(
        gradient: ZhidieColors.brandGradient,
        borderRadius: BorderRadius.only(
          topLeft: Radius.circular(12),
          bottomLeft: Radius.circular(12),
        ),
      ),
      child: Column(
        mainAxisAlignment: MainAxisAlignment.center,
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          const ZhidieLogo(size: 88),
          const SizedBox(height: 24),
          const Text(
            '知迭云电脑',
            style: TextStyle(
                fontSize: 30, fontWeight: FontWeight.w700, color: Colors.white),
          ),
          const SizedBox(height: 12),
          Text(
            '随时随地，连接你的云电脑',
            style:
                TextStyle(fontSize: 15, color: Colors.white.withOpacity(0.85)),
          ),
          const SizedBox(height: 32),
          _featureLine(Icons.bolt_outlined, '一键连接，即开即用'),
          _featureLine(Icons.lock_outline, '端到端加密，安全可靠'),
          _featureLine(Icons.support_agent_outlined, '专属客服，随时为你服务'),
        ],
      ),
    );
  }

  Widget _featureLine(IconData icon, String text) {
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 6),
      child: Row(
        children: [
          Icon(icon, size: 18, color: Colors.white.withOpacity(0.9)),
          const SizedBox(width: 10),
          Text(text,
              style: TextStyle(
                  fontSize: 13, color: Colors.white.withOpacity(0.9))),
        ],
      ),
    );
  }

  Widget _buildCard(BuildContext context, bool constraintsWide) {
    final radius = constraintsWide
        ? const BorderRadius.only(
            topRight: Radius.circular(12),
            bottomRight: Radius.circular(12),
          )
        : BorderRadius.circular(12);
    final accent = ZhidieColors.accent(context);
    return Container(
      padding: const EdgeInsets.fromLTRB(36, 36, 36, 20),
      decoration: BoxDecoration(
        color: ZhidieColors.card(context),
        borderRadius: radius,
        boxShadow: ZhidieColors.cardShadow(context),
      ),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        mainAxisAlignment: MainAxisAlignment.center,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          if (!constraintsWide) ...[
            const Center(child: ZhidieLogo(size: 64)),
            const SizedBox(height: 12),
          ],
          Text(
            constraintsWide ? '欢迎登录' : '知迭云电脑',
            textAlign: constraintsWide ? TextAlign.start : TextAlign.center,
            style: TextStyle(
              fontSize: 22,
              fontWeight: FontWeight.w600,
              color: ZhidieColors.text(context),
            ),
          ),
          const SizedBox(height: 6),
          Text(
            '登录后即可查看并连接你的云电脑',
            textAlign: constraintsWide ? TextAlign.start : TextAlign.center,
            style:
                TextStyle(fontSize: 13, color: ZhidieColors.subText(context)),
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
            decoration: const InputDecoration(
              hintText: '账号',
              prefixIcon: Icon(Icons.person_outline),
              contentPadding:
                  EdgeInsets.symmetric(horizontal: 12, vertical: 14),
            ),
          ),
          const SizedBox(height: 14),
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
              prefixIcon: const Icon(Icons.lock_outline),
              contentPadding:
                  const EdgeInsets.symmetric(horizontal: 12, vertical: 14),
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
          SizedBox(
            height: 22,
            child: _error == null
                ? Text(
                    '登录状态将保存在本机，下次打开自动登录',
                    style: TextStyle(
                        fontSize: 12, color: ZhidieColors.subText(context)),
                  )
                : Row(
                    children: [
                      Icon(Icons.error_outline,
                          size: 16, color: Theme.of(context).colorScheme.error),
                      const SizedBox(width: 6),
                      Expanded(
                        child: Text(
                          _error!,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(
                              fontSize: 13,
                              color: Theme.of(context).colorScheme.error),
                        ),
                      ),
                    ],
                  ),
          ),
          const SizedBox(height: 14),
          SizedBox(
            height: 44,
            child: ElevatedButton(
              onPressed: _inProgress ? null : _login,
              style: ElevatedButton.styleFrom(
                backgroundColor: accent,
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
                  : const Text('登 录',
                      style:
                          TextStyle(fontSize: 16, fontWeight: FontWeight.w600)),
            ),
          ),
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
      ),
    );
  }
}

import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:window_manager/window_manager.dart';

import '../models/platform_model.dart';
import 'zhidie_dialog_style.dart';
import 'zhidie_glass.dart';
import 'zhidie_theme.dart';

class ZhidieSupportCard extends StatefulWidget {
  final String? boundName;
  const ZhidieSupportCard({Key? key, required this.boundName}) : super(key: key);

  @override
  State<ZhidieSupportCard> createState() => _ZhidieSupportCardState();
}

class _ZhidieSupportCardState extends State<ZhidieSupportCard>
    with WindowListener, WidgetsBindingObserver {
  Timer? _timer;
  Map<String, dynamic>? _state;
  bool _visible = false;
  Future<void>? _reading;
  bool _dialogOpen = false;

  @override
  void initState() {
    super.initState();
    windowManager.addListener(this);
    WidgetsBinding.instance.addObserver(this);
    _checkVisibility();
  }

  @override
  void didUpdateWidget(covariant ZhidieSupportCard oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.boundName != oldWidget.boundName) _refresh();
  }

  Future<void> _checkVisibility() async {
    try {
      final visible = await windowManager.isVisible();
      final minimized = await windowManager.isMinimized();
      if (mounted) _setVisible(visible && !minimized);
    } catch (_) {
      if (mounted) _setVisible(false);
    }
  }

  void _setVisible(bool visible) {
    if (_visible == visible) return;
    _visible = visible;
    _timer?.cancel();
    if (visible) {
      _refresh();
      _timer = Timer.periodic(const Duration(seconds: 30), (_) => _refresh());
    }
  }

  @override
  void onWindowEvent(String eventName) {
    if (['show', 'restore', 'maximize', 'focus', 'blur'].contains(eventName)) {
      _checkVisibility();
    } else if (eventName == 'hide' || eventName == 'minimize') {
      _setVisible(false);
    }
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) {
      _checkVisibility();
    } else if (state == AppLifecycleState.hidden ||
        state == AppLifecycleState.paused ||
        state == AppLifecycleState.detached) {
      _setVisible(false);
    }
  }

  Future<void> _refresh() async {
    if (!mounted || !_visible) return;
    final pending = _reading;
    if (pending != null) {
      await pending;
      return;
    }
    final reading = _readState();
    setState(() {
      _reading = reading;
    });
    await reading;
    if (mounted) setState(() => _reading = null);
  }

  Future<void> _readState() async {
    Map<String, dynamic>? state;
    try {
      if ((await bind.mainZhidieBoundName()).isNotEmpty) {
        final decoded = jsonDecode(await bind.mainZhidieSupportGet());
        if (decoded is Map<String, dynamic> &&
            ['bound', 'lease_active', 'allow', 'has_debug']
                .every((key) => decoded[key] is bool) &&
            decoded['bound'] == true) {
          state = decoded;
        }
      }
    } catch (_) {
      // Unavailable or malformed local state must not expose stale controls.
      state = null;
    }
    if (mounted) setState(() => _state = state);
  }

  Future<void> _showSettings(
      {required bool allow, bool changePassword = false}) async {
    if (_reading != null || _dialogOpen) return;
    setState(() => _dialogOpen = true);
    try {
      final saved = await showDialog<bool>(
        context: context,
        barrierDismissible: false,
        barrierColor: zhidieDialogBarrierColor(Colors.black54, context),
        builder: (_) =>
            _SupportDialog(allow: allow, changePassword: changePassword),
      );
      if (!mounted) return;
      setState(() => _dialogOpen = false);
      if (saved == true) {
        await _reading;
        await _refresh();
      }
    } finally {
      if (mounted && _dialogOpen) setState(() => _dialogOpen = false);
    }
  }

  @override
  void dispose() {
    _timer?.cancel();
    windowManager.removeListener(this);
    WidgetsBinding.instance.removeObserver(this);
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final state = _state;
    if (state == null) return const SizedBox.shrink();
    final leased = state['lease_active'] == true;
    final allow = state['allow'] == true;
    final dark = ZhidieColors.isDark(context);
    final accent = ZhidieColors.accent(context);
    final color = !leased
        ? ZhidieColors.subText(context)
        : allow
            ? accent
            : dark ? ZhidieColors.darkWarning : const Color(0xFFC27A10);
    final enabled = leased && _reading == null && !_dialogOpen;
    return Padding(
      padding: const EdgeInsets.only(top: 12),
      child: ZhidieFrost(
        radius: 16,
        child: Padding(
          padding: const EdgeInsets.all(14),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Row(children: [
                if (allow && leased)
                  Icon(Icons.verified_user_outlined, size: 22, color: color)
                else
                  Stack(alignment: Alignment.center, children: [
                    Icon(Icons.shield_outlined, size: 22, color: color),
                    Icon(Icons.lock_outline, size: 11, color: color),
                  ]),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    !leased || allow ? '允许客服远程调试' : '已关闭客服直接调试',
                    style: const TextStyle(
                        fontSize: 13, fontWeight: FontWeight.w600),
                  ),
                ),
                Switch(
                  value: leased && allow,
                  activeColor: dark ? ZhidieColors.darkOnAccent : ZhidieColors.panelLight,
                  activeTrackColor: accent,
                  onChanged:
                      enabled ? (value) => _showSettings(allow: value) : null,
                ),
              ]),
              Text(
                !leased
                    ? '未出租时不可设置'
                    : allow
                        ? '客服可直接连入这台云电脑帮你排查问题'
                        : '客服需凭调试密码连接',
                style: TextStyle(
                    fontSize: 12,
                    height: 1.7,
                    color: ZhidieColors.subText(context)),
              ),
              if (leased && allow) ...[
                const SizedBox(height: 10),
                Container(
                  padding: const EdgeInsets.all(10),
                  decoration: BoxDecoration(
                    color: accent.withOpacity(0.08),
                    borderRadius: BorderRadius.circular(10),
                  ),
                  child: Text(
                      '关闭后，客服必须向你要调试密码才能连入。\n已连接的客服不会被断开。',
                      style: TextStyle(
                          fontSize: 12, height: 1.7, color: accent)),
                ),
              ],
              if (leased && !allow)
                Align(
                  alignment: Alignment.centerLeft,
                  child: TextButton(
                    onPressed: enabled
                        ? () => _showSettings(allow: false, changePassword: true)
                        : null,
                    style: TextButton.styleFrom(
                        foregroundColor: accent),
                    child: const Text('修改调试密码 ›'),
                  ),
                ),
            ],
          ),
        ),
      ),
    );
  }
}

class _SupportDialog extends StatefulWidget {
  final bool allow;
  final bool changePassword;
  const _SupportDialog({required this.allow, required this.changePassword});

  @override
  State<_SupportDialog> createState() => _SupportDialogState();
}

class _SupportDialogState extends State<_SupportDialog> {
  final _formKey = GlobalKey<FormState>();
  final _password = TextEditingController();
  final _confirmation = TextEditingController();
  bool _obscurePassword = true;
  bool _obscureConfirmation = true;
  bool _saving = false;
  String _error = '';

  Future<void> _save() async {
    if (_saving || (!widget.allow && !_formKey.currentState!.validate())) return;
    setState(() {
      _saving = true;
      _error = '';
    });
    String error;
    try {
      error = await bind.mainZhidieSupportSet(
          allow: widget.allow,
          debugPassword: widget.allow ? '' : _password.text);
    } catch (_) {
      error = '设置失败，请稍后重试';
    }
    if (!mounted) return;
    if (error.isEmpty) {
      Navigator.of(context).pop(true);
    } else {
      setState(() {
        _saving = false;
        _error = error;
      });
    }
  }

  @override
  void dispose() {
    _password.clear();
    _confirmation.clear();
    _password.dispose();
    _confirmation.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return PopScope(
      canPop: !_saving,
      child: zhidieDialogBlur(AlertDialog(
        scrollable: true,
        insetPadding: const EdgeInsets.all(8),
        title: Text(widget.allow
            ? '重新允许客服远程调试？客服将不再需要调试密码。'
            : widget.changePassword
                ? '修改调试密码'
                : '关闭客服直接调试'),
        content: SizedBox(
          width: (MediaQuery.of(context).size.width - 64).clamp(180.0, 360.0),
          child: Form(
            key: _formKey,
            autovalidateMode: AutovalidateMode.onUserInteraction,
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                if (!widget.allow) ...[
                  Text(
                      '关闭后，客服需要您提供调试密码才能连接维护。请设置调试密码（6–32 位）。',
                      style: TextStyle(
                          fontSize: 14,
                          height: 1.7,
                          color: ZhidieColors.subText(context))),
                  const SizedBox(height: 16),
                  TextFormField(
                    controller: _password,
                    enabled: !_saving,
                    obscureText: _obscurePassword,
                    autocorrect: false,
                    enableSuggestions: false,
                    enableIMEPersonalizedLearning: false,
                    decoration: InputDecoration(
                      labelText: '调试密码',
                      errorMaxLines: 2,
                      suffixIcon: IconButton(
                        tooltip: _obscurePassword ? '显示密码' : '隐藏密码',
                        onPressed: _saving
                            ? null
                            : () => setState(
                                () => _obscurePassword = !_obscurePassword),
                        icon: Icon(_obscurePassword
                            ? Icons.visibility_outlined
                            : Icons.visibility_off_outlined),
                      ),
                    ),
                    validator: (value) =>
                        value == null || value.length < 6 || value.length > 32
                            ? '调试密码须为 6–32 位'
                            : null,
                  ),
                  const SizedBox(height: 12),
                  TextFormField(
                    controller: _confirmation,
                    enabled: !_saving,
                    obscureText: _obscureConfirmation,
                    autocorrect: false,
                    enableSuggestions: false,
                    enableIMEPersonalizedLearning: false,
                    decoration: InputDecoration(
                      labelText: '确认密码',
                      errorMaxLines: 2,
                      suffixIcon: IconButton(
                        tooltip: _obscureConfirmation ? '显示密码' : '隐藏密码',
                        onPressed: _saving
                            ? null
                            : () => setState(() =>
                                _obscureConfirmation = !_obscureConfirmation),
                        icon: Icon(_obscureConfirmation
                            ? Icons.visibility_outlined
                            : Icons.visibility_off_outlined),
                      ),
                    ),
                    validator: (value) =>
                        value != _password.text ? '两次输入的密码不一致' : null,
                    onFieldSubmitted: (_) => _save(),
                  ),
                ],
                if (_error.isNotEmpty)
                  Padding(
                    padding: const EdgeInsets.only(top: 12),
                    child: Text(_error,
                        style: TextStyle(color: ZhidieColors.destructive(context))),
                  ),
              ],
            ),
          ),
        ),
        actions: [
          OutlinedButton(
            onPressed: _saving ? null : () => Navigator.of(context).pop(),
            child: const Text('取消'),
          ),
          ElevatedButton(
            onPressed: _saving ? null : _save,
            child: _saving
                ? const SizedBox(
                    width: 16,
                    height: 16,
                    child: CircularProgressIndicator(strokeWidth: 2))
                : Text(widget.allow ? '允许' : '确定'),
          ),
        ],
      )),
    );
  }
}

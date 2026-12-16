import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';

import '../common.dart'
    show CustomAlertDialog, gFFI, globalKey, isWeb, showToast, windowOnTop, connect;
import '../models/platform_model.dart';
import 'zhidie_platform.dart';
import 'zhidie_account_password.dart';
import 'zhidie_connect_link.dart';
import 'zhidie_dialog_style.dart';
import 'zhidie_theme.dart';

const _failureText = '链接无效或已过期';
const _processingText = '上一条连接链接正在处理，请稍候再试';
const _dialogTag = 'zhidie-go';
final _ticketPattern = RegExp(r'^[A-Za-z0-9_-]{43}$');
_GoRequest? _activeGo;

bool zhidieHandleGoLink({List<String>? cmdArgs, Uri? uri, String? uriString}) {
  Uri? link;
  if (cmdArgs != null && cmdArgs.isNotEmpty) {
    link = Uri.tryParse(cmdArgs.first);
  } else {
    link = uri ?? (uriString == null ? null : Uri.tryParse(uriString));
  }
  if (link == null || link.authority != 'zhidie-go') return false;
  if (!zhidieDesktopClient || isWeb || bind.isIncomingOnly()) return false;
  if (cmdArgs != null && cmdArgs.isNotEmpty &&
      !cmdArgs.first.startsWith(bind.mainUriPrefixSync())) return false;
  if (zhidieMacClient && link.scheme != 'zhidiedesk') return false;
  final ticket = link.path.startsWith('/') ? link.path.substring(1) : link.path;
  final current = _activeGo;
  if (current != null && current._state != 'failed') {
    unawaited(zhidieShowConnectLinkWindow(() => windowOnTop(null))
        .then((_) => showToast(_processingText)));
    return true;
  }
  current?.close();
  final request = _GoRequest();
  _activeGo = request;
  // Cold-start handling hides the main window after handleUriLink returns.
  unawaited(Future<void>.delayed(Duration.zero, () => request.open(ticket)));
  return true;
}

class _GoRequest {
  Timer? _timer;
  StateSetter? _rebuild;
  String _state = 'redeeming';
  String _name = '';
  String _error = '';

  bool get _active => identical(_activeGo, this);

  Future<void> open(String ticket) async {
    if (!_active) return;
    await zhidieShowConnectLinkWindow(() => windowOnTop(null));
    if (!_active) return;
    if (ticket.length != 43 || !_ticketPattern.hasMatch(ticket)) {
      _fail(_failureText);
    } else {
      try {
        final error = bind.mainZhidieGoRedeem(ticket: ticket);
        if (error == _processingText) {
          // A cancelled dialog can leave a redemption running in the native client.
          _activeGo = null;
          showToast(error);
          return;
        }
        if (error.isNotEmpty) _fail(error);
      } catch (_) {
        _fail(_failureText);
      }
    }
    try {
      final closed = gFFI.dialogManager.show<void>((setState, _, context) {
        _rebuild = setState;
        return _build(context);
      }, tag: _dialogTag, forceGlobal: true);
      if (_state != 'failed') {
        _timer = Timer.periodic(const Duration(seconds: 1), (_) => _poll());
      }
      await closed;
    } finally {
      close();
    }
  }

  void _poll() {
    if (!_active) return;
    try {
      final status = jsonDecode(bind.mainZhidieGoStatus());
      if (status is! Map<String, dynamic>) {
        _fail(_failureText);
        return;
      }
      switch (status['state']) {
        case 'idle':
        case 'redeeming':
        case 'waiting':
          _state = status['state'] == 'waiting' ? 'waiting' : 'redeeming';
          _name = status['name'] is String ? status['name'] : '';
          _rebuild?.call(() {});
          break;
        case 'ready':
          final id = status['id'];
          var password = status.remove('password');
          final context = globalKey.currentContext;
          if (id is! String || id.isEmpty || password is! String ||
              password.isEmpty || context == null) {
            password = null;
            _fail(_failureText);
            return;
          }
          try {
            close();
            connect(context, id, password: password, isSharedPassword: false);
          } finally {
            password = null;
          }
          break;
        case 'failed':
          _fail(status['error'] is String ? status['error'] : '');
          final context = globalKey.currentContext;
          if (status['code'] == zhidiePasswordChangeRequiredCode &&
              context != null) {
            unawaited(zhidieCheckPasswordChange(context).then((opened) {
              if (opened) close();
            }));
          }
          break;
        default:
          _fail(_failureText);
      }
    } catch (_) {
      _fail(_failureText);
    }
  }

  void _fail(String error) {
    _timer?.cancel();
    _state = 'failed';
    _error = error.isEmpty ? _failureText : error;
    _rebuild?.call(() {});
  }

  void close() {
    _timer?.cancel();
    _rebuild = null;
    if (!_active) return;
    _activeGo = null;
    gFFI.dialogManager.dismissByTag(_dialogTag);
  }

  CustomAlertDialog _build(BuildContext context) {
    final failed = _state == 'failed';
    final waiting = _state == 'waiting';
    return CustomAlertDialog(
      title: failed
          ? Row(mainAxisSize: MainAxisSize.min, children: const [
              ZhidieDialogIcon(icon: Icons.warning_amber_rounded,
                  color: ZhidieColors.orange),
              SizedBox(width: 12),
              Text('无法连接'),
            ])
          : null,
      content: SizedBox(width: 340, child: failed
          ? Text(_error)
          : Column(mainAxisSize: MainAxisSize.min, children: [
              const SizedBox(height: 16),
              const CircularProgressIndicator(),
              const SizedBox(height: 24),
              Text(waiting ? '云电脑准备中，请稍候…'
                  : '正在连接 ${_name.isEmpty ? '云电脑' : _name}…',
                  textAlign: TextAlign.center),
              if (waiting) ...[
                const SizedBox(height: 8),
                Text('通常不超过 1 分钟', style: TextStyle(fontSize: 12,
                    color: ZhidieColors.subText(context))),
              ],
            ])),
      actions: [OutlinedButton(onPressed: close,
          child: Text(failed ? '关闭' : '取消'))],
      onCancel: failed ? close : null,
    );
  }
}

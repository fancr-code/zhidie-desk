import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:get/get.dart' show Obx;

import '../common.dart' show gFFI;
import '../models/platform_model.dart';
import '../utils/http_service.dart' as http;
import 'zhidie_dialog_style.dart';
import 'zhidie_error.dart';
import 'zhidie_glass.dart';
import 'zhidie_theme.dart';

(String, String) get _account => (gFFI.userModel.userName.value,
    bind.mainGetLocalOption(key: 'access_token'));

Widget zhidieLanInbound() => Obx(() {
      final account = _account;
      if (account.$1.isEmpty || account.$2.isEmpty) {
        return const SizedBox.shrink();
      }
      return _InboundSwitch(account);
    });

class _InboundSwitch extends StatefulWidget {
  final (String, String) account;
  const _InboundSwitch(this.account);

  @override
  State<_InboundSwitch> createState() => _InboundSwitchState();
}

enum _Phase { hidden, ready, saving, readFailed }

class _InboundSwitchState extends State<_InboundSwitch> {
  // The Rust bridge tracks one request per URL, even across dialog instances.
  static Future<void>? _pending;
  _Phase _phase = _Phase.hidden;
  /// What the platform lets this account's cloud PCs reach: off, ssh or all.
  String _mode = 'off';
  /// The mode is saved but the platform has not applied the tighter rule yet.
  bool _stale = false;
  String _error = '';

  @override
  void initState() {
    super.initState();
    _request();
  }

  @override
  void didUpdateWidget(_InboundSwitch oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.account != oldWidget.account) {
      _mode = 'off';
      _request();
    }
  }

  Future<void> _request([String? value]) async {
    if (value != null && _phase != _Phase.ready) return;
    final account = widget.account;
    setState(() {
      _phase = value == null ? _Phase.hidden : _Phase.saving;
      _error = '';
    });
    while (_pending != null) {
      await _pending;
    }
    if (!mounted || account != widget.account) return;
    _pending = _send(account, value);
    try {
      await _pending;
    } finally {
      _pending = null;
    }
  }

  Future<void> _send((String, String) account, String? value) async {
    bool current() => mounted && account == widget.account &&
        account == _account && ModalRoute.of(context)?.isActive != false;

    final fallback = value == null ? '无法读取连接设置，请重试' : '无法保存连接设置，请重试';
    bool uncertain;
    var replied = false;
    try {
      final api = await bind.mainGetApiServer();
      if (!current()) return;
      final resp = await http.post(Uri.parse('$api/zhidie/lan/inbound'),
          headers: {
            'Authorization': 'Bearer ${account.$2}',
            'Content-Type': 'application/json',
          },
          body: jsonEncode({if (value != null) 'mode': value}));
      if (!current()) return;
      if (value == null && resp.statusCode == 404) {
        setState(() => _phase = _Phase.hidden);
        return;
      }
      final Map<String, dynamic> body = jsonDecode(utf8.decode(resp.bodyBytes));
      if (resp.statusCode == 200) {
        final mode = body['mode'] as String;
        setState(() {
          _mode = mode;
          _stale = body['pending'] == true;
          if (_stale) _error = '设置已保存，但局域网规则还没更新，平台会自动重试';
          _phase = _Phase.ready;
        });
        return;
      }
      final message = body['error'];
      _error = zhidieError(message,
          fallback: message is String && RegExp(r'[\u4e00-\u9fff]').hasMatch(message)
              ? message
              : fallback);
      // On a 503 the platform may have stored the switch without applying it yet.
      uncertain = resp.statusCode == 408 || resp.statusCode >= 500;
      replied = true;
    } catch (e) {
      if (!current()) return;
      _error = zhidieError(e, fallback: value == null ? fallback : '未收到保存回复');
      uncertain = true;
    }
    if (value != null && uncertain) {
      await _send(account, null);
      if (!replied && current() && _phase == _Phase.ready &&
          _mode == value && !_stale) {
        setState(() => _error = '');
      }
      return;
    }
    setState(() => _phase = value == null ? _Phase.readFailed : _Phase.ready);
  }

  Future<void> _openAll() async {
    final account = widget.account;
    final ok = await showDialog<bool>(
      context: context,
      barrierColor: zhidieDialogBarrierColor(Colors.black54, context),
      builder: (context) => zhidieDialogBlur(AlertDialog(
        title: const Text('放通全部端口？'),
        content: const SizedBox(width: 400, child: Text(
            '你租的云电脑将能访问这个账号下所有电脑上开着的服务，包括共享文件夹和远程桌面。'
            '如果云电脑中了病毒或被别人控制，你的电脑也可能受影响。不用时请关掉。')),
        actions: [
          OutlinedButton(onPressed: () => Navigator.of(context).pop(false),
              child: const Text('取消')),
          FilledButton(onPressed: () => Navigator.of(context).pop(true),
              child: const Text('放通')),
        ],
      )),
    );
    if (ok == true && mounted && account == widget.account) _request('all');
  }

  Widget _row(String title, String detail, bool value, void Function(bool) onChanged,
      {bool busy = false}) {
    return Row(children: [
      Expanded(child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Text(title, style: Theme.of(context).textTheme.titleSmall),
          const SizedBox(height: 4),
          Text(detail, style: TextStyle(fontSize: 13, color: ZhidieColors.caption(context))),
        ],
      )),
      if (busy)
        const SizedBox(width: 16, height: 16,
            child: CircularProgressIndicator(strokeWidth: 2)),
      Switch(value: value, onChanged: _phase == _Phase.ready ? onChanged : null),
    ]);
  }

  @override
  Widget build(BuildContext context) {
    if (_phase == _Phase.hidden) return const SizedBox.shrink();
    final on = _mode != 'off';
    final all = _mode == 'all';
    return Padding(
      padding: const EdgeInsets.only(top: 16),
      child: ZhidieFrost(radius: 12, child: Padding(
        padding: const EdgeInsets.fromLTRB(16, 12, 8, 12),
        child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          _row('允许云电脑访问我的电脑',
              '开启后，你租的云电脑可以用 SSH（22 端口）和 ping 连到这个账号下的所有电脑。默认关闭，需要时再开。',
              on, (value) => _request(value ? 'ssh' : 'off'),
              busy: _phase == _Phase.saving),
          if (on) ...[
            const SizedBox(height: 12),
            _row('放通全部端口',
                all ? '已放通，你的电脑和云电脑可以互相访问。'
                    : '共享文件夹、远程桌面等也能从云电脑连过来，你的电脑和云电脑可以互相访问。',
                all, (value) => value ? _openAll() : _request('ssh')),
            const SizedBox(height: 12),
            Text('用 SSH 还要在电脑上打开它：Mac 打开「系统设置 → 通用 → 共享 → 远程登录」，'
                'Windows 安装并启动「OpenSSH 服务器」。关闭开关后不能再新建连接，已经连上的不会马上断开。',
                style: TextStyle(fontSize: 13, color: ZhidieColors.caption(context))),
          ],
          if (_error.isNotEmpty) ...[
            const SizedBox(height: 8),
            Row(children: [
              Expanded(child: Text(_error, style: TextStyle(
                  fontSize: 13, color: ZhidieColors.dangerText(context)))),
              if (_phase == _Phase.readFailed)
                TextButton(onPressed: _request, child: const Text('重试')),
            ]),
          ],
        ]),
      )),
    );
  }
}

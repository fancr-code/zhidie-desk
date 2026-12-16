import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../common.dart';
import '../models/platform_model.dart';
import '../utils/http_service.dart' as http;
import 'zhidie_error.dart';
import 'zhidie_glass.dart';
import 'zhidie_theme.dart';

/// 宿主机 Mac 的运维局域网：员工在知迭客户端「服务器直连」生成接入码，粘贴到这里，本机以服务器身份
/// 加入该员工的虚拟局域网。只提交凭据：开关由被控端服务随凭据一起存（src/zhidie_lan_host_mac.rs），状态写在 lan.json。
const _kOptOps = 'zhidie-lan-ops';
const _kOptAuth = 'zhidie-lan-ops-auth';

/// Accepts the bare code or the whole `curl … | sudo sh -s -- <code>` line it is shown in.
String? zhidieLanCodeFrom(String text) {
  final words = text.trim().split(RegExp(r'\s+'));
  final last = words.isEmpty ? '' : words.last;
  return RegExp(r'^[A-Za-z0-9_-]{20,64}$').hasMatch(last) ? last : null;
}

/// [msg] is the service's own text; 'rejoin' means the one-time code is spent and only a new one helps.
String zhidieHostLanError(Object? msg) => msg == 'rejoin'
    ? '没有加入成功，或这台服务器已被移除。请点「断开」，再粘贴新的接入码。'
    : zhidieError(msg, fallback: '局域网连接异常，请重试');

class ZhidieHostLanCard extends StatefulWidget {
  const ZhidieHostLanCard({Key? key}) : super(key: key);

  @override
  State<ZhidieHostLanCard> createState() => _ZhidieHostLanCardState();
}

class _ZhidieHostLanCardState extends State<ZhidieHostLanCard> {
  final _code = TextEditingController();
  Timer? _timer;
  bool _busy = false;
  String _error = '';
  Map<String, dynamic> _status = {};

  bool get _on => bind.mainGetOptionSync(key: _kOptOps) == 'Y';

  @override
  void initState() {
    super.initState();
    _read();
    _timer = Timer.periodic(const Duration(seconds: 2), (_) => _read());
  }

  @override
  void dispose() {
    _timer?.cancel();
    _code.dispose();
    super.dispose();
  }

  void _read() {
    Map<String, dynamic> status = {};
    try {
      final file = File('/Library/Application Support/${bind.mainGetAppNameSync()}/lan.json');
      if (file.existsSync()) status = jsonDecode(file.readAsStringSync());
    } catch (_) {}
    if (mounted) setState(() => _status = status);
  }

  /// The service stores the switch; wait for it to show here. False: it was refused.
  Future<bool> _submit(String auth) async {
    await bind.mainSetOption(key: _kOptAuth, value: auth);
    for (var i = 0; i < 25 && mounted && _on != auth.isNotEmpty; i++) {
      await Future.delayed(const Duration(milliseconds: 200));
    }
    return _on == auth.isNotEmpty;
  }

  Future<void> _join() async {
    final code = zhidieLanCodeFrom(_code.text);
    if (code == null) {
      setState(() => _error = '请粘贴「服务器直连」里生成的接入码');
      return;
    }
    setState(() {
      _busy = true;
      _error = '';
    });
    try {
      final api = await bind.mainGetApiServer();
      final resp = await http.post(Uri.parse('$api/zhidie/lan/server-join'),
          headers: {'Content-Type': 'application/json'},
          body: jsonEncode({'code': code, 'hostname': Platform.localHostname, 'arch': 'arm64'}));
      final Map<String, dynamic> body = jsonDecode(utf8.decode(resp.bodyBytes));
      if (!mounted) return;
      if (bind.mainGetOptionSync(key: 'zhidie-lan-host') != 'Y' ||
          bind.mainGetOptionSync(key: 'zhidie-lan') == 'Y') {
        _error = '本机的绑定状态已变化，请刷新后重试';
      } else if (resp.statusCode == 200) {
        final joined = await _submit(jsonEncode({...body, 'force': true}));
        if (!mounted) return;
        _code.clear();
        if (!joined) _error = '加入没有生效，请重新生成接入码后再试';
      } else {
        _error = zhidieError(body['error'], fallback: '加入失败，请检查接入码后重试（HTTP ${resp.statusCode}）');
      }
    } catch (_) {
      _error = '无法连接平台，请检查网络后重试';
    }
    if (mounted) setState(() => _busy = false);
  }

  Future<void> _leave() async {
    setState(() => _busy = true);
    final left = await _submit('');
    if (mounted) {
      setState(() {
        _busy = false;
        _error = left ? '' : '断开没有生效，请重试';
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    // The heartbeat after binding says whether this is a host: Mac; _timer picks that up.
    if (bind.mainGetOptionSync(key: 'zhidie-lan-host') != 'Y') return const SizedBox.shrink();
    final on = _on;
    final state = _status['state'] ?? '';
    final ip = (_status['ip'] ?? '').toString();
    final running = on && state == 'Running' && ip.isNotEmpty;
    final small = Theme.of(context).textTheme.bodySmall;
    return Padding(
      padding: const EdgeInsets.only(top: 12),
      child: ZhidieFrost(radius: 16, child: Padding(
        padding: const EdgeInsets.all(16),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Row(children: [
              Icon(Icons.lan_outlined, size: 18, color: ZhidieColors.accent(context)),
              const SizedBox(width: 8),
              Expanded(child: Text('运维局域网', style: Theme.of(context).textTheme.titleSmall)),
              if (on)
                Text(running ? '已连接' : state == 'Error' ? '连接异常' : '连接中',
                    style: TextStyle(fontSize: 12,
                        color: running ? ZhidieColors.online : ZhidieColors.subText(context))),
            ]),
            const SizedBox(height: 8),
            if (!on) ...[
              Text('在你的知迭云电脑「服务器直连」里添加服务器，把接入码粘贴到这里。'
                  '加入后只有你账号下的设备能访问本机（例如 SSH）。', style: small),
              const SizedBox(height: 10),
              TextField(
                controller: _code,
                enabled: !_busy,
                decoration: const InputDecoration(isDense: true, hintText: '接入码'),
                onSubmitted: (_) => _join(),
              ),
              const SizedBox(height: 10),
              FilledButton(onPressed: _busy ? null : _join, child: const Text('加入')),
            ] else ...[
              if (running)
                InkWell(
                  onTap: () {
                    Clipboard.setData(ClipboardData(text: ip));
                    showToast('已复制 $ip');
                  },
                  child: Row(children: [
                    Text('本机地址  $ip'),
                    const SizedBox(width: 4),
                    Icon(Icons.copy, size: 14, color: ZhidieColors.subText(context)),
                  ]),
                )
              else if (state == 'Error' && (_status['msg'] ?? '').toString().isNotEmpty)
                Text(zhidieHostLanError(_status['msg']), style: small),
              const SizedBox(height: 10),
              OutlinedButton(onPressed: _busy ? null : _leave, child: const Text('断开')),
            ],
            if (_error.isNotEmpty) ...[
              const SizedBox(height: 8),
              Text(_error, style: TextStyle(fontSize: 12, color: Theme.of(context).colorScheme.error)),
            ],
          ],
        ),
      )),
    );
  }
}

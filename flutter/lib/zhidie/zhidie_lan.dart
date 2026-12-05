import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../common.dart';
import '../models/platform_model.dart';
import '../utils/http_service.dart' as http;
import 'zhidie_theme.dart';
import 'zhidie_glass.dart';
import 'zhidie_dialog_style.dart';

/// 知迭虚拟局域网. The server process runs the LAN (src/zhidie_lan.rs); the UI only sets
/// these options and reads the status it publishes.
const _kOptLan = 'zhidie-lan';
const _kOptAuth = 'zhidie-lan-auth';
const _kOptStatus = 'zhidie-lan-status';

DateTime? _lastAutoJoin;

bool get _canUseLan => !isWindows || bind.isIncomingOnly() || bind.isDisableAccount() ||
    gFFI.userModel.isLogin;

Future<void> zhidieStopLoggedOutCustomerLan() async {
  if (!isWindows || bind.isIncomingOnly() || bind.isDisableAccount() ||
      gFFI.userModel.isLogin ||
      bind.mainGetLocalOption(key: 'access_token').isNotEmpty) return;
  await bind.mainSetOption(key: _kOptLan, value: '');
  await bind.mainSetOption(key: _kOptAuth, value: '');
}

class ZhidieLanPeer {
  final String name;
  final String ip;
  final bool online;
  ZhidieLanPeer(this.name, this.ip, this.online);

  /// Cloud PCs join as "zd-<peer id>".
  String? get cloudPcId => name.startsWith('zd-') ? name.substring(3) : null;
}

class ZhidieLanStatus {
  final String state;
  final String ip;
  final String msg;
  final List<ZhidieLanPeer> peers;
  ZhidieLanStatus(this.state, this.ip, this.msg, this.peers);

  static ZhidieLanStatus read() {
    if (!_canUseLan) return ZhidieLanStatus('', '', '', []);
    try {
      final v = jsonDecode(bind.mainGetOptionSync(key: _kOptStatus));
      return ZhidieLanStatus(
        v['state'] ?? '',
        v['ip'] ?? '',
        v['msg'] ?? '',
        [
          for (final p in (v['peers'] as List? ?? []))
            ZhidieLanPeer(p['name'] ?? '', p['ip'] ?? '', p['online'] == true)
        ],
      );
    } catch (_) {
      return ZhidieLanStatus('', '', '', []);
    }
  }

  bool get enabled => _canUseLan && bind.mainGetOptionSync(key: _kOptLan) == 'Y';
  bool get running => state == 'Running';

  String get label {
    if (!enabled) return '未开启';
    switch (state) {
      case 'Running':
        return '已连接';
      case 'Error':
        return msg.isEmpty ? '出错了' : msg;
      case 'NeedsLogin':
      case 'NeedsMachineAuth':
        return '正在加入…';
      default:
        return '正在启动…';
    }
  }

  /// The cloud PC's LAN address, for its card.
  String? ipOf(String peerId) {
    for (final p in peers) {
      if (p.cloudPcId == peerId && p.ip.isNotEmpty) return p.ip;
    }
    return null;
  }
}

/// Polls the published status while a widget is visible.
mixin _LanPolling<T extends StatefulWidget> on State<T> {
  ZhidieLanStatus lan = ZhidieLanStatus.read();
  Timer? _lanTimer;

  @override
  void initState() {
    super.initState();
    _lanTimer = Timer.periodic(const Duration(seconds: 2), (_) async {
      if (!mounted || !_canUseLan) return;
      setState(() => lan = ZhidieLanStatus.read());
      if (!lan.enabled || lan.state != 'NeedsLogin' ||
          bind.isIncomingOnly() || !gFFI.userModel.isLogin) return;
      final now = DateTime.now();
      if (_lastAutoJoin != null &&
          now.difference(_lastAutoJoin!) < const Duration(minutes: 5)) return;
      _lastAutoJoin = now;
      try {
        final error = await _join();
        if (error.isNotEmpty) debugPrint('zhidie LAN auto join failed: $error');
      } catch (e) {
        debugPrint('zhidie LAN auto join failed: $e');
      }
    });
  }

  @override
  void dispose() {
    _lanTimer?.cancel();
    super.dispose();
  }
}

Future<String> _join() async {
  if (!_canUseLan) return '请先登录';
  final api = await bind.mainGetApiServer();
  if (!_canUseLan) return '请先登录';
  final resp = await http.post(Uri.parse('$api/zhidie/lan/join'),
      headers: {...getHttpHeaders(), 'Content-Type': 'application/json'},
      body: jsonEncode({'hostname': Platform.localHostname}));
  final Map<String, dynamic> body = jsonDecode(utf8.decode(resp.bodyBytes));
  if (resp.statusCode != 200) {
    return (body['error'] ?? '加入失败（HTTP ${resp.statusCode}）').toString();
  }
  if (!_canUseLan) return '请先登录';
  await bind.mainSetOption(key: _kOptAuth, value: jsonEncode(body));
  return '';
}

/// Header button on 我的云电脑: shows the LAN state and opens the LAN dialog.
class ZhidieLanButton extends StatefulWidget {
  const ZhidieLanButton({Key? key}) : super(key: key);

  @override
  State<ZhidieLanButton> createState() => _ZhidieLanButtonState();
}

class _ZhidieLanButtonState extends State<ZhidieLanButton>
    with _LanPolling<ZhidieLanButton> {
  @override
  Widget build(BuildContext context) {
    final color = !lan.enabled
        ? ZhidieColors.subText(context)
        : lan.running
            ? ZhidieColors.accent(context)
            : ZhidieColors.orange;
    return TextButton.icon(
      onPressed: () => showDialog(
          context: context, builder: (_) => const ZhidieLanDialog()),
      icon: Icon(Icons.lan_outlined, size: 18, color: color),
      label: const Text('局域网'),
      style: TextButton.styleFrom(foregroundColor: ZhidieColors.accent(context)),
    );
  }
}

class ZhidieLanDialog extends StatefulWidget {
  const ZhidieLanDialog({Key? key}) : super(key: key);

  @override
  State<ZhidieLanDialog> createState() => _ZhidieLanDialogState();
}

class _ZhidieLanDialogState extends State<ZhidieLanDialog>
    with _LanPolling<ZhidieLanDialog> {
  bool _busy = false;
  String _error = '';

  Future<void> _toggle(bool on) async {
    if (!_canUseLan) return;
    setState(() {
      _busy = true;
      _error = '';
    });
    try {
      if (on) {
        await bind.mainSetOption(key: _kOptLan, value: 'Y');
        _error = await _join();
      } else {
        await bind.mainSetOption(key: _kOptLan, value: '');
      }
    } catch (e) {
      _error = '无法连接平台：$e';
    }
    if (mounted) {
      setState(() {
        _busy = false;
        lan = ZhidieLanStatus.read();
      });
    }
  }

  String _peerName(ZhidieLanPeer p) {
    final id = p.cloudPcId;
    if (id == null) return p.name;
    for (final peer in gFFI.abModel.currentAbPeers) {
      if (peer.id == id) {
        return peer.alias.trim().isNotEmpty ? peer.alias.trim() : '云电脑 $id';
      }
    }
    return '云电脑 $id';
  }

  Widget _copyable(String ip) {
    return InkWell(
      onTap: () {
        Clipboard.setData(ClipboardData(text: ip));
        showToast('已复制 $ip');
      },
      child: Row(mainAxisSize: MainAxisSize.min, children: [
        SelectableText(ip),
        const SizedBox(width: 4),
        Icon(Icons.copy, size: 14, color: ZhidieColors.subText(context)),
      ]),
    );
  }

  @override
  Widget build(BuildContext context) {
    final installed = bind.mainIsInstalled();
    final on = lan.enabled;
    final accent = ZhidieColors.accent(context);
    final state = !installed
        ? '待安装'
        : !on
            ? '未加入'
            : lan.running
                ? '已连接'
                : lan.state == 'Error'
                    ? '连接异常'
                    : '连接中';
    final stateColor = installed && on && lan.running
        ? ZhidieColors.online
        : ZhidieColors.subText(context);
    return zhidieDialogBlur(AlertDialog(
      scrollable: true,
      titlePadding: const EdgeInsets.fromLTRB(24, 24, 24, 0),
      contentPadding: const EdgeInsets.all(24),
      actionsPadding: const EdgeInsets.fromLTRB(24, 0, 24, 24),
      title: Row(children: [
        const ZhidieDialogIcon(icon: Icons.lan_outlined),
        const SizedBox(width: 12),
        const Text('虚拟局域网',
            style: TextStyle(fontSize: 17, fontWeight: FontWeight.w600)),
        const Spacer(),
        Container(
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 5),
          decoration: BoxDecoration(
            color: stateColor.withOpacity(0.1),
            borderRadius: BorderRadius.circular(20),
          ),
          child: Text(state,
              style: TextStyle(fontSize: 12, color: stateColor)),
        ),
      ]),
      content: SizedBox(
        width: 392,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            ZhidieFrost(radius: 12, child: Padding(
              padding: const EdgeInsets.fromLTRB(12, 8, 4, 8),
              child: Row(children: [
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text('加入虚拟局域网',
                          style: Theme.of(context).textTheme.titleSmall),
                      const SizedBox(height: 4),
                      Text(installed ? '让本机与云电脑安全互通' : '安装后可开启，设备仅对自己可见',
                          style: Theme.of(context).textTheme.bodySmall),
                    ],
                  ),
                ),
                if (_busy)
                  const SizedBox(
                    width: 16,
                    height: 16,
                    child: CircularProgressIndicator(strokeWidth: 2),
                  ),
                Switch(
                  value: on,
                  onChanged: (!installed || _busy) ? null : _toggle,
                ),
              ]),
            )),
            const SizedBox(height: 16),
            Text(
              '开启后，本机和分配给你的云电脑在同一个局域网里，可以用下面的地址访问共享文件夹、'
              '远程桌面或游戏联机。只有你自己的设备之间能互相访问。',
              style: TextStyle(fontSize: 14, color: ZhidieColors.subText(context)),
            ),
            if (!installed) ...[
              const SizedBox(height: 16),
              ZhidieFrost(radius: 12, child: Padding(
                padding: const EdgeInsets.all(12),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
                      Icon(Icons.info_outline, size: 18, color: accent),
                      const SizedBox(width: 8),
                      Expanded(
                        child: Text('安装知迭云电脑后，即可使用虚拟局域网。',
                            style: TextStyle(fontSize: 13, color: accent)),
                      ),
                    ]),
                    if (!bind.isDisableInstallation()) ...[
                      const SizedBox(height: 12),
                      Align(
                        alignment: Alignment.centerRight,
                        child: FilledButton(
                          onPressed: () => bind.mainGotoInstall(),
                          child: const Text('立即安装'),
                        ),
                      ),
                    ],
                  ],
                ),
              )),
            ],
            if (installed) ...[
              const SizedBox(height: 16),
              Text('我的设备', style: Theme.of(context).textTheme.titleSmall),
              const SizedBox(height: 12),
              ZhidieFrost(radius: 12,
                child: Column(children: [
                  if (on && lan.ip.isNotEmpty)
                    _deviceRow('本机', lan.ip, lan.running),
                  if (on && lan.running)
                    for (final p in lan.peers) ...[
                      const Divider(height: 1),
                      _deviceRow(_peerName(p), p.ip, p.online),
                    ],
                  if (!on || !lan.running || lan.peers.isEmpty)
                    Padding(
                      padding: const EdgeInsets.all(16),
                      child: Row(children: [
                        Icon(Icons.devices_outlined,
                            size: 22, color: ZhidieColors.subText(context)),
                        const SizedBox(width: 12),
                        Expanded(
                          child: Text(
                              !on
                                  ? '开启后即可查看设备地址'
                                  : !lan.running
                                      ? lan.label
                                      : '暂时没有其他设备',
                              style: Theme.of(context).textTheme.bodySmall),
                        ),
                      ]),
                    ),
                ]),
              ),
            ],
            if (_error.isNotEmpty) ...[
              const SizedBox(height: 12),
              Text(_error,
                  style: TextStyle(
                      fontSize: 13, color: Theme.of(context).colorScheme.error)),
            ],
          ],
        ),
      ),
      actions: [
        OutlinedButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('关闭'),
        ),
      ],
    ));
  }

  Widget _deviceRow(String name, String ip, bool online) {
    return Padding(
      padding: const EdgeInsets.all(12),
      child: Row(children: [
        Icon(Icons.circle,
            size: 8,
            color: online ? ZhidieColors.online : ZhidieColors.offline),
        const SizedBox(width: 12),
        Expanded(child: Text(name, overflow: TextOverflow.ellipsis)),
        const SizedBox(width: 12),
        _copyable(ip),
      ]),
    );
  }
}

/// Host build: one line under the platform binding button; the platform puts the cloud PC on
/// its customer's LAN.
class ZhidieLanHostLine extends StatefulWidget {
  const ZhidieLanHostLine({Key? key}) : super(key: key);

  @override
  State<ZhidieLanHostLine> createState() => _ZhidieLanHostLineState();
}

class _ZhidieLanHostLineState extends State<ZhidieLanHostLine>
    with _LanPolling<ZhidieLanHostLine> {
  @override
  Widget build(BuildContext context) {
    // Always one line, so the fixed-size host window never has to grow.
    final text = !lan.enabled
        ? '局域网：未加入'
        : lan.running && lan.ip.isNotEmpty
            ? '局域网：${lan.ip}'
            : '局域网：${lan.label}';
    return Padding(
      padding: const EdgeInsets.only(bottom: 4),
      child: Text(text,
          style: TextStyle(fontSize: 12, color: ZhidieColors.subText(context))),
    );
  }
}

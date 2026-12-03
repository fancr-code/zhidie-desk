import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../common.dart';
import '../models/platform_model.dart';
import '../utils/http_service.dart' as http;
import 'zhidie_theme.dart';

/// 知迭虚拟局域网. The server process runs the LAN (src/zhidie_lan.rs); the UI only sets
/// these options and reads the status it publishes.
const _kOptLan = 'zhidie-lan';
const _kOptAuth = 'zhidie-lan-auth';
const _kOptStatus = 'zhidie-lan-status';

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

  bool get enabled => bind.mainGetOptionSync(key: _kOptLan) == 'Y';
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
    _lanTimer = Timer.periodic(const Duration(seconds: 2), (_) {
      if (mounted) setState(() => lan = ZhidieLanStatus.read());
    });
  }

  @override
  void dispose() {
    _lanTimer?.cancel();
    super.dispose();
  }
}

Future<String> _join() async {
  final api = await bind.mainGetApiServer();
  final resp = await http.post(Uri.parse('$api/zhidie/lan/join'),
      headers: {...getHttpHeaders(), 'Content-Type': 'application/json'},
      body: jsonEncode({'hostname': Platform.localHostname}));
  final Map<String, dynamic> body = jsonDecode(utf8.decode(resp.bodyBytes));
  if (resp.statusCode != 200) {
    return (body['error'] ?? '加入失败（HTTP ${resp.statusCode}）').toString();
  }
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
            ? Colors.green
            : Colors.orange;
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
        SelectableText(ip, style: const TextStyle(fontFamily: 'monospace')),
        const SizedBox(width: 4),
        Icon(Icons.copy, size: 14, color: ZhidieColors.subText(context)),
      ]),
    );
  }

  @override
  Widget build(BuildContext context) {
    final installed = bind.mainIsInstalled();
    final on = lan.enabled;
    return AlertDialog(
      title: Row(children: [
        const Text('虚拟局域网'),
        const Spacer(),
        if (_busy)
          const SizedBox(
              width: 16,
              height: 16,
              child: CircularProgressIndicator(strokeWidth: 2)),
        Switch(
          value: on,
          onChanged: (!installed || _busy) ? null : _toggle,
        ),
      ]),
      content: SizedBox(
        width: 440,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(
              '开启后，本机和分配给你的云电脑在同一个局域网里，可以用下面的地址访问共享文件夹、'
              '远程桌面或游戏联机。只有你自己的设备之间能互相访问。',
              style: TextStyle(fontSize: 12, color: ZhidieColors.subText(context)),
            ),
            const SizedBox(height: 12),
            if (!installed)
              const Text('需要先安装知迭云电脑才能使用虚拟局域网。',
                  style: TextStyle(color: Colors.orange)),
            if (installed) ...[
              Row(children: [
                const Text('状态：'),
                Flexible(child: Text(lan.label)),
              ]),
              if (on && lan.ip.isNotEmpty) ...[
                const SizedBox(height: 6),
                Row(children: [const Text('本机地址：'), _copyable(lan.ip)]),
              ],
              if (_error.isNotEmpty) ...[
                const SizedBox(height: 6),
                Text(_error, style: const TextStyle(color: Colors.red)),
              ],
              if (on && lan.running) ...[
                const SizedBox(height: 14),
                Text('我的设备',
                    style: TextStyle(
                        fontWeight: FontWeight.w600,
                        color: ZhidieColors.text(context))),
                const SizedBox(height: 6),
                if (lan.peers.isEmpty)
                  Text('暂时没有其他设备',
                      style: TextStyle(color: ZhidieColors.subText(context))),
                for (final p in lan.peers)
                  Padding(
                    padding: const EdgeInsets.symmetric(vertical: 4),
                    child: Row(children: [
                      Icon(Icons.circle,
                          size: 9,
                          color: p.online ? Colors.green : Colors.grey),
                      const SizedBox(width: 8),
                      Expanded(
                          child: Text(_peerName(p),
                              overflow: TextOverflow.ellipsis)),
                      _copyable(p.ip),
                    ]),
                  ),
              ],
            ],
          ],
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('关闭'),
        ),
      ],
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

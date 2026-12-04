import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../common.dart' show showToast;
import '../models/platform_model.dart';
import 'zhidie_glass.dart';
import 'zhidie_lan.dart';
import 'zhidie_theme.dart';

const _promptMissing = '请先刷新 T3 Code 状态';
const _pasteHint = '已复制。粘贴到云电脑里的智能体（Claude Code / Codex）对话框';
final _dangerStyle = OutlinedButton.styleFrom(
    foregroundColor: ZhidieColors.danger,
    backgroundBuilder: zhidieDangerButtonLayer);

class ZhidieT3Device {
  final String id;
  final String name;
  final bool? online;
  final bool expired;
  const ZhidieT3Device(
      {required this.id, required this.name, this.online, this.expired = false});
}

class _T3Status {
  final String state;
  final String step;
  final String version;
  final bool healthy;
  final bool hasLink;
  final String error;
  const _T3Status(this.state, this.step, this.version, this.healthy,
      this.hasLink, this.error);

  static _T3Status read(String id) {
    try {
      final json = jsonDecode(bind.mainZhidieT3Status(id: id));
      if (json is Map<String, dynamic>) {
        String text(String key) => json[key] is String ? json[key] : '';
        return _T3Status(text('state').isEmpty ? 'idle' : text('state'),
            text('step'), text('version'), json['healthy'] == true,
            json['has_link'] == true, text('error'));
      }
    } catch (_) {}
    return const _T3Status('idle', '', '', false, false, '');
  }

  bool get busy => state == 'queued' || state == 'running';
}

/// Tools → T3 Code: install T3 Code on the customer's cloud PCs and pair it
/// over the virtual LAN. Links and the prompt text stay on the Rust side or
/// the clipboard; nothing here is persisted.
class ZhidieT3Panel extends StatefulWidget {
  final List<ZhidieT3Device> devices;
  const ZhidieT3Panel({Key? key, required this.devices}) : super(key: key);

  @override
  State<ZhidieT3Panel> createState() => _ZhidieT3PanelState();
}

class _ZhidieT3PanelState extends State<ZhidieT3Panel> {
  final _status = <String, _T3Status>{};
  final _openWhenDone = <String>{};
  final _notes = <String, String>{};
  Timer? _poll;

  @override
  void initState() {
    super.initState();
    _poll = Timer.periodic(const Duration(milliseconds: 1500), (_) => _readAll());
  }

  @override
  void dispose() {
    _poll?.cancel();
    super.dispose();
  }

  void _readAll() {
    if (!mounted) return;
    for (final device in widget.devices) {
      final previous = _status[device.id];
      final next = _T3Status.read(device.id);
      _status[device.id] = next;
      if (previous != null && previous.busy && next.state == 'done' &&
          _openWhenDone.remove(device.id) && next.hasLink) {
        _open(device.id);
      } else if (next.state == 'failed') {
        _openWhenDone.remove(device.id);
      }
    }
    setState(() {});
  }

  bool _start(String id, String action, {bool openAfter = false}) {
    final error = bind.mainZhidieT3Start(id: id, action: action);
    if (error.isNotEmpty) {
      setState(() => _notes[id] = error);
      return false;
    }
    _notes.remove(id);
    if (openAfter) {
      _openWhenDone.add(id);
    } else {
      _openWhenDone.remove(id);
    }
    _readAll();
    return true;
  }

  void _open(String id) {
    final error = bind.mainZhidieT3Open(id: id);
    setState(() {
      if (error.isEmpty) {
        _notes.remove(id);
      } else {
        _notes[id] = error;
      }
    });
  }

  void _onOpen(String id) {
    if (_status[id]?.hasLink == true) {
      _open(id);
    } else {
      _start(id, 'pair', openAfter: true);
    }
  }

  Future<void> _copyPrompt(String id) async {
    final text = bind.mainZhidieT3Prompt(id: id);
    if (text.isEmpty || text == _promptMissing) {
      setState(() => _notes[id] = text.isEmpty ? _promptMissing : text);
      return;
    }
    await Clipboard.setData(ClipboardData(text: text));
    if (!mounted) return;
    setState(() => _notes.remove(id));
    showToast(_pasteHint, timeout: const Duration(seconds: 4));
  }

  Future<void> _uninstall(ZhidieT3Device device) async {
    final ok = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('卸载 T3 Code'),
        content: Text('将从「${device.name}」移除 T3 Code 服务、防火墙规则和配对数据。'
            '云电脑里的 Claude Code / Codex 不受影响。'),
        actions: [
          OutlinedButton(onPressed: () => Navigator.of(context).pop(false),
              child: const Text('取消')),
          OutlinedButton(onPressed: () => Navigator.of(context).pop(true),
              style: _dangerStyle, child: const Text('卸载')),
        ],
      ),
    );
    if (ok == true && mounted) _start(device.id, 'uninstall');
  }

  @override
  Widget build(BuildContext context) {
    final sub = ZhidieColors.subText(context);
    return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      Row(children: [
        Text('T3 Code', style: TextStyle(fontSize: 20,
            fontWeight: FontWeight.w700, color: ZhidieColors.text(context))),
        const SizedBox(width: 8),
        Text('选装', style: TextStyle(fontSize: 12, color: sub)),
      ]),
      const SizedBox(height: 6),
      Text('在云电脑上安装 T3 Code，通过虚拟局域网从本机使用云电脑里的 '
          'Claude Code / Codex。需要先开启虚拟局域网，并登录云电脑桌面。',
          style: TextStyle(fontSize: 12.5, height: 1.6, color: sub)),
      Align(alignment: Alignment.centerLeft, child: TextButton.icon(
        onPressed: () => showDialog<void>(
            context: context, builder: (_) => const ZhidieLanDialog()),
        icon: const Icon(Icons.lan_outlined, size: 16),
        label: const Text('虚拟局域网设置'))),
      const SizedBox(height: 8),
      if (widget.devices.isEmpty)
        Padding(padding: const EdgeInsets.symmetric(vertical: 40),
          child: Center(child: Text('你名下还没有云电脑',
              style: TextStyle(color: sub))))
      else
        for (final device in widget.devices) ...[
          _row(context, device),
          const SizedBox(height: 12),
        ],
    ]);
  }

  Widget _row(BuildContext context, ZhidieT3Device device) {
    final status = _status[device.id] ?? _T3Status.read(device.id);
    final installed = status.version.isNotEmpty;
    final busy = status.busy;
    final enabled = !busy && !device.expired;
    final sub = ZhidieColors.subText(context);
    final String line;
    Color lineColor = sub;
    switch (status.state) {
      case 'queued':
        line = '排队中…';
        break;
      case 'running':
        line = status.step.isEmpty ? '进行中…' : '进行中 · ${status.step}';
        break;
      case 'done':
        if (installed) {
          line = 'T3 Code ${status.version} · ${status.healthy ? '服务正常' : '服务未就绪'}';
          lineColor = status.healthy ? ZhidieColors.onlineText : ZhidieColors.orange;
        } else {
          line = status.step.isEmpty ? '未安装' : status.step;
        }
        break;
      case 'failed':
        line = status.error.isEmpty ? '操作失败，请稍后重试' : status.error;
        lineColor = ZhidieColors.danger;
        break;
      default:
        line = '状态未知，点「刷新状态」查看';
    }
    final note = _notes[device.id];
    Widget action(String label, VoidCallback? onTap, {bool primary = false,
        bool danger = false}) => Padding(
      padding: const EdgeInsets.only(right: 8, top: 8),
      child: primary
          ? FilledButton(onPressed: onTap, child: Text(label))
          : OutlinedButton(
              onPressed: onTap,
              style: danger ? _dangerStyle : null,
              child: Text(label)),
    );
    return ZhidieFrost(radius: 18, child: Padding(
      padding: const EdgeInsets.fromLTRB(18, 14, 18, 14),
      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Row(children: [
          Container(width: 8, height: 8, decoration: BoxDecoration(
              shape: BoxShape.circle,
              color: device.online == true ? ZhidieColors.online
                  : ZhidieColors.offline)),
          const SizedBox(width: 8),
          Expanded(child: Text(device.name, maxLines: 1,
              overflow: TextOverflow.ellipsis, style: TextStyle(fontSize: 15,
                  fontWeight: FontWeight.w600, color: ZhidieColors.text(context)))),
          if (device.expired)
            const Text('已到期', style: TextStyle(
                fontSize: 12, color: ZhidieColors.danger)),
        ]),
        const SizedBox(height: 6),
        SelectableText(line, style: TextStyle(fontSize: 12.5, color: lineColor)),
        if (busy) ...[
          const SizedBox(height: 8),
          ClipRRect(borderRadius: BorderRadius.circular(2),
            child: const LinearProgressIndicator(minHeight: 3)),
        ],
        if (note != null && note.isNotEmpty) ...[
          const SizedBox(height: 6),
          SelectableText(note, style: const TextStyle(
              fontSize: 12, color: ZhidieColors.danger)),
        ],
        Wrap(children: [
          action(installed ? '重新安装' : '安装',
              enabled ? () => _start(device.id, 'install', openAfter: true) : null,
              primary: !installed),
          action('打开', enabled ? () => _onOpen(device.id) : null,
              primary: installed),
          action('复制话术', enabled ? () => _copyPrompt(device.id) : null),
          action('刷新状态', enabled ? () => _start(device.id, 'status') : null),
          action('卸载', enabled ? () => _uninstall(device) : null, danger: true),
        ]),
      ]),
    ));
  }
}

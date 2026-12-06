import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:qr_flutter/qr_flutter.dart';

import '../common.dart' show showToast;
import '../models/platform_model.dart';
import 'zhidie_glass.dart';
import 'zhidie_lan.dart';
import 'zhidie_t3_bridge.dart';
import 'zhidie_t3_ssh.dart';
import 'zhidie_theme.dart';

const _promptMissing = '请先刷新 T3 Code 状态';
const _pasteHint = '已复制。粘贴到云电脑里的智能体（Claude Code / Codex）对话框';
const _linkUsed = '链接已使用，如需在其他设备配对请重新配对';
const _needDesktop = '请先安装 T3 Code 桌面版';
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
  final String action;
  const _T3Status(this.state, this.step, this.version, this.healthy,
      this.hasLink, this.error, [this.action = '']);

  static _T3Status read(String id) {
    try {
      final json = jsonDecode(bind.mainZhidieT3Status(id: id));
      if (json is Map<String, dynamic>) {
        String text(String key) => json[key] is String ? json[key] : '';
        return _T3Status(text('state').isEmpty ? 'idle' : text('state'),
            text('step'), text('version'), json['healthy'] == true,
            json['has_link'] == true, text('error'), text('action'));
      }
    } catch (_) {}
    return const _T3Status('idle', '', '', false, false, '');
  }

  bool get busy => state == 'queued' || state == 'running';
}

class _T3Link {
  final String url;
  final DateTime expires;
  bool used = false;
  _T3Link(this.url, this.expires);

  static _T3Link? read(String id) {
    try {
      final json = jsonDecode(bind.mainZhidieT3Link(id: id));
      if (json is Map<String, dynamic> && json['url'] is String &&
          (json['url'] as String).isNotEmpty) {
        return _T3Link(json['url'], _expiry(json['expires']));
      }
    } catch (_) {}
    return null;
  }

  // Epoch seconds, epoch milliseconds, seconds left or an ISO time.
  static DateTime _expiry(dynamic value) {
    final now = DateTime.now();
    if (value is String) {
      final at = DateTime.tryParse(value);
      if (at != null) return at.toLocal();
      value = num.tryParse(value);
    }
    if (value is! num || value <= 0) return now.add(const Duration(minutes: 10));
    final n = value.toInt();
    if (n > 1000000000000) return DateTime.fromMillisecondsSinceEpoch(n);
    if (n > 1000000000) return DateTime.fromMillisecondsSinceEpoch(n * 1000);
    return now.add(Duration(seconds: n));
  }

  Duration get left => expires.difference(DateTime.now());
  bool get live => !used && left > Duration.zero;
}

/// Compares dotted versions part by part as numbers, so 0.1.9 < 0.1.13.
int _compareVersions(String a, String b) {
  final x = a.split('.'), y = b.split('.');
  for (var i = 0; i < x.length || i < y.length; i++) {
    final p = i < x.length ? x[i] : '0', q = i < y.length ? y[i] : '0';
    final m = int.tryParse(p), n = int.tryParse(q);
    final c = m != null && n != null ? m.compareTo(n) : p.compareTo(q);
    if (c != 0) return c;
  }
  return 0;
}

class _T3Desktop {
  final bool installed;
  final String state;
  final int progress;
  final String error;
  final String version;
  const _T3Desktop(this.installed, this.state, this.progress, this.error,
      [this.version = '']);

  static _T3Desktop read() {
    try {
      final json = jsonDecode(bind.mainZhidieT3DesktopStatus());
      if (json is Map<String, dynamic>) {
        final progress = json['progress'];
        return _T3Desktop(
            json['installed'] == true,
            json['state'] is String ? json['state'] : 'idle',
            progress is num ? progress.clamp(0, 100).toInt() : 0,
            json['error'] is String ? json['error'] : '',
            json['version'] is String ? json['version'] : '');
      }
    } catch (_) {}
    return const _T3Desktop(false, 'idle', 0, '');
  }

  bool get busy => state == 'downloading' || state == 'installing';

  // T3 Code refuses to pair across versions.
  bool mismatches(String cloud) =>
      installed && version.isNotEmpty && cloud.isNotEmpty && version != cloud;
}

/// Tools → T3 Code: install T3 Code on the customer's cloud PCs and pair it
/// over the virtual LAN. The pairing link is held in memory only while its
/// card is shown; nothing here is persisted or logged.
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
  final _links = <String, _T3Link>{};
  var _desktop = _T3Desktop.read();
  var _desktopNote = '';
  String? _appAfterInstall;
  Timer? _poll;
  Timer? _tick;

  @override
  void initState() {
    super.initState();
    _poll = Timer.periodic(const Duration(milliseconds: 1500), (_) => _readAll());
    _tick = Timer.periodic(const Duration(seconds: 1), (_) {
      if (mounted && _links.isNotEmpty) setState(() {});
    });
  }

  @override
  void dispose() {
    _poll?.cancel();
    _tick?.cancel();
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
        _showLink(device.id);
      } else if (next.state == 'failed') {
        _openWhenDone.remove(device.id);
      }
    }
    final installing = _desktop.busy;
    _desktop = _T3Desktop.read();
    if (installing && !_desktop.busy) {
      final id = _appAfterInstall;
      _appAfterInstall = null;
      if (_desktop.installed && id != null && _links[id]?.live == true) {
        _openTarget(id, 'app');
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
    if (action != 'status') _links.remove(id);
    if (openAfter) {
      _openWhenDone.add(id);
    } else {
      _openWhenDone.remove(id);
    }
    _readAll();
    return true;
  }

  void _showLink(String id) {
    final link = _T3Link.read(id);
    setState(() {
      if (link == null) {
        _links.remove(id);
        _notes[id] = '没有拿到配对链接，请重试';
      } else {
        _links[id] = link;
        _notes.remove(id);
      }
    });
  }

  void _onOpen(String id) {
    if (_T3Link.read(id) != null) {
      _showLink(id);
    } else {
      _start(id, 'pair', openAfter: true);
    }
  }

  void _openTarget(String id, String target) {
    final error = bind.mainZhidieT3OpenTarget(id: id, target: target);
    setState(() {
      if (error.isEmpty) {
        _links[id]?.used = true;
        _notes.remove(id);
      } else {
        _notes[id] = error;
        if (error == _needDesktop) _desktop = _T3Desktop.read();
      }
    });
  }

  void _installDesktop({String? openFor}) {
    final error = bind.mainZhidieT3DesktopInstall();
    setState(() {
      _desktopNote = error;
      _appAfterInstall = error.isEmpty ? openFor : null;
      if (error.isEmpty) _desktop = _T3Desktop.read();
    });
  }

  Future<void> _copyLink(String url) async {
    await Clipboard.setData(ClipboardData(text: url));
    showToast('已复制配对链接');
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
        Text('云端智能体', style: TextStyle(fontSize: 20,
            fontWeight: FontWeight.w700, color: ZhidieColors.text(context))),
        const SizedBox(width: 8),
        Text('基于 T3 Code · 选装', style: TextStyle(fontSize: 12, color: sub)),
      ]),
      const SizedBox(height: 6),
      Text('在本机使用云电脑上的 Claude Code / Codex 智能体。智能体在云电脑上运行，'
          '用的是你自己的 AI 账号。需要先开启虚拟局域网，并登录云电脑桌面。',
          style: TextStyle(fontSize: 12.5, height: 1.6, color: sub)),
      Align(alignment: Alignment.centerLeft, child: TextButton.icon(
        onPressed: () => showDialog<void>(
            context: context, builder: (_) => const ZhidieLanDialog()),
        icon: const Icon(Icons.lan_outlined, size: 16),
        label: const Text('虚拟局域网设置'))),
      const SizedBox(height: 8),
      _localDesktop(context),
      const SizedBox(height: 12),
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
        if (status.action == 'bridge-on' && status.step.isNotEmpty) {
          line = status.step;
        } else if (installed) {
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
    final link = _links[device.id];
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
        if (_desktop.mismatches(status.version))
          _versionMismatch(device.id, status.version, enabled),
        if (installed)
          ZhidieBridgeModeSwitch(
            deviceId: device.id, deviceName: device.name,
            enabled: enabled && device.online == true,
            onError: (error) => setState(() => _notes[device.id] = error)),
        if (installed)
          ZhidieSshServers(deviceId: device.id,
              enabled: enabled && device.online == true),
        if (link != null) _pairCard(context, device.id, link, enabled),
        Wrap(children: [
          action(installed ? '重新安装' : '安装',
              enabled ? () => _start(device.id, 'install', openAfter: true) : null,
              primary: !installed),
          if (link == null)
            action('打开', enabled ? () => _onOpen(device.id) : null,
                primary: installed),
          action('复制话术', enabled ? () => _copyPrompt(device.id) : null),
          action('刷新状态', enabled ? () => _start(device.id, 'status') : null),
          action('卸载', enabled ? () => _uninstall(device) : null, danger: true),
        ]),
      ]),
    ));
  }

  Widget _versionMismatch(String id, String cloud, bool enabled) {
    final desktop = _desktop;
    final cloudOlder = _compareVersions(cloud, desktop.version) < 0;
    final String label;
    VoidCallback? onTap;
    if (cloudOlder) {
      label = '更新云电脑 T3 Code';
      if (enabled) onTap = () => _start(id, 'install');
    } else {
      label = desktop.state == 'downloading'
          ? '正在下载 ${desktop.progress}%'
          : desktop.state == 'installing' ? '正在安装…' : '更新桌面版';
      if (!desktop.busy) onTap = () => _installDesktop();
    }
    return Padding(
      padding: const EdgeInsets.only(top: 6),
      child: Row(children: [
        const Icon(Icons.sync_problem_rounded, size: 15, color: ZhidieColors.orange),
        const SizedBox(width: 6),
        Flexible(child: Text('桌面版 ${desktop.version} 与云电脑 $cloud 不一致',
            style: const TextStyle(fontSize: 12.5, color: ZhidieColors.orange))),
        const SizedBox(width: 4),
        TextButton(
          style: TextButton.styleFrom(minimumSize: const Size(0, 30),
              padding: const EdgeInsets.symmetric(horizontal: 8),
              tapTargetSize: MaterialTapTargetSize.shrinkWrap),
          onPressed: onTap,
          child: Text(label)),
      ]),
    );
  }

  Widget _desktopProgress() => ClipRRect(
      borderRadius: BorderRadius.circular(2),
      child: LinearProgressIndicator(minHeight: 3,
          value: _desktop.state == 'downloading' && _desktop.progress > 0
              ? _desktop.progress / 100 : null));

  Widget _localDesktop(BuildContext context) {
    final desktop = _desktop;
    final String line;
    Color color = ZhidieColors.subText(context);
    if (desktop.state == 'downloading') {
      line = '正在下载 ${desktop.progress}%';
    } else if (desktop.state == 'installing') {
      line = '正在安装…';
    } else if (desktop.installed) {
      line = desktop.version.isEmpty ? '已安装' : '已安装 · ${desktop.version}';
      color = ZhidieColors.onlineText;
    } else if (desktop.state == 'failed') {
      line = desktop.error.isEmpty ? '安装失败，请重试'
          : desktop.error == '桌面版安装失败' ? '桌面版安装失败，请先关闭 T3 Code 再重试'
          : desktop.error;
      color = ZhidieColors.danger;
    } else {
      line = '未安装 · 约 395 MB';
    }
    return ZhidieFrost(radius: 14, child: Padding(
      padding: const EdgeInsets.fromLTRB(16, 10, 16, 10),
      child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
        Row(children: [
          Icon(Icons.desktop_windows_outlined, size: 18,
              color: ZhidieColors.accent(context)),
          const SizedBox(width: 10),
          Text('本机 T3 Code 桌面版', style: TextStyle(
              fontSize: 13, color: ZhidieColors.text(context))),
          const SizedBox(width: 10),
          Expanded(child: Text(line, maxLines: 1, overflow: TextOverflow.ellipsis,
              style: TextStyle(fontSize: 12, color: color))),
          if (!desktop.installed && !desktop.busy)
            FilledButton(onPressed: () => _installDesktop(),
                child: Text(desktop.state == 'failed' ? '重试' : '一键安装')),
        ]),
        if (desktop.busy) ...[const SizedBox(height: 8), _desktopProgress()],
        if (_desktopNote.isNotEmpty) ...[
          const SizedBox(height: 6),
          SelectableText(_desktopNote, style: const TextStyle(
              fontSize: 12, color: ZhidieColors.danger)),
        ],
      ]),
    ));
  }

  Widget _pairCard(BuildContext context, String id, _T3Link link, bool enabled) {
    final dark = ZhidieColors.isDark(context);
    final sub = ZhidieColors.subText(context);
    final left = link.left;
    final live = link.live;
    final desktop = _desktop;
    final String state;
    if (link.used) {
      state = '已使用';
    } else if (!live) {
      state = '已过期，请重新配对';
    } else {
      state = '${left.inMinutes}:${(left.inSeconds % 60).toString().padLeft(2, '0')} 后过期';
    }
    Widget button(String label, VoidCallback? onTap, {bool primary = false}) =>
        Padding(
          padding: const EdgeInsets.only(right: 8, top: 10),
          child: primary
              ? FilledButton(onPressed: onTap, child: Text(label))
              : OutlinedButton(onPressed: onTap, child: Text(label)),
        );
    final Widget openApp;
    if (desktop.busy) {
      openApp = button(desktop.state == 'downloading'
          ? '正在下载 ${desktop.progress}%' : '正在安装…', null, primary: true);
    } else if (desktop.installed) {
      openApp = button('在 T3 Code 打开', () => _openTarget(id, 'app'),
          primary: true);
    } else {
      openApp = button('安装 T3 Code 桌面版',
          () => _installDesktop(openFor: id), primary: true);
    }
    return Container(
      margin: const EdgeInsets.only(top: 12),
      padding: const EdgeInsets.all(14),
      decoration: BoxDecoration(
        color: Colors.white.withOpacity(dark ? 0.06 : 0.55),
        borderRadius: BorderRadius.circular(14),
        border: Border.all(color: Colors.white.withOpacity(dark ? 0.12 : 0.95)),
      ),
      child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Stack(children: [
          Container(
            padding: const EdgeInsets.all(8),
            decoration: BoxDecoration(color: Colors.white,
                borderRadius: BorderRadius.circular(10)),
            child: QrImageView(data: link.url, version: QrVersions.auto,
                size: 120, backgroundColor: Colors.white, gapless: false),
          ),
          if (!live)
            Positioned.fill(child: Container(
              alignment: Alignment.center,
              decoration: BoxDecoration(color: Colors.white.withOpacity(0.86),
                  borderRadius: BorderRadius.circular(10)),
              child: Text(link.used ? '已使用' : '已过期', style: const TextStyle(
                  fontSize: 13, color: ZhidieColors.muted)),
            )),
        ]),
        const SizedBox(width: 16),
        Expanded(child: Column(crossAxisAlignment: CrossAxisAlignment.start,
            children: [
          Row(children: [
            Text('配对链接', style: TextStyle(fontSize: 14,
                fontWeight: FontWeight.w600, color: ZhidieColors.text(context))),
            const SizedBox(width: 10),
            Text(state, style: TextStyle(fontSize: 12,
                color: !live && !link.used ? ZhidieColors.danger : sub)),
          ]),
          const SizedBox(height: 4),
          Text('其他设备扫码即可配对；本机直接点下面的按钮。',
              style: TextStyle(fontSize: 12, color: sub)),
          const SizedBox(height: 8),
          Container(
            padding: const EdgeInsets.only(left: 8),
            decoration: BoxDecoration(
                color: ZhidieColors.text(context).withOpacity(0.04),
                borderRadius: BorderRadius.circular(8)),
            child: Row(children: [
              Expanded(child: Text(link.url, maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(fontSize: 11.5, fontFamily: 'Consolas',
                      color: sub))),
              TextButton.icon(
                  onPressed: live ? () => _copyLink(link.url) : null,
                  icon: const Icon(Icons.copy_rounded, size: 14),
                  label: const Text('复制')),
            ]),
          ),
          if (link.used) ...[
            const SizedBox(height: 8),
            const Text(_linkUsed, style: TextStyle(
                fontSize: 12, color: ZhidieColors.orange)),
          ],
          Wrap(children: [
            if (live) openApp,
            if (live) button('在浏览器打开', () => _openTarget(id, 'browser')),
            button('重新配对',
                enabled ? () => _start(id, 'pair', openAfter: true) : null,
                primary: !live),
          ]),
          if (live) ...[
            const SizedBox(height: 8),
            Text('浏览器里改中文：设置 → 语言 → 中文（简体）',
                style: TextStyle(fontSize: 12, color: sub)),
          ],
        ])),
      ]),
    );
  }
}

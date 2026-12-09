import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:qr_flutter/qr_flutter.dart';
import 'package:url_launcher/url_launcher.dart';

import '../common.dart' show showToast;
import '../models/platform_model.dart';
import 'zhidie_dialog_style.dart' show zhidieDialogBarrierColor, zhidieDialogBlur;
import 'zhidie_elevated_drop.dart' show zhidieProcessElevated;
import 'zhidie_glass.dart';
import 'zhidie_lan.dart';
import 'zhidie_privacy.dart'
    show ZhidieBridgeTokenPanel, ZhidieStopAllBridgesButton, zhidieConfirm, zhidieStopAllBridges;
import 'zhidie_t3_bridge.dart';
import 'zhidie_t3_ssh.dart';
import 'zhidie_theme.dart';

const _promptMissing = '请先刷新 T3 Code 状态';
const _pasteHint = '已复制。粘贴到云电脑里的智能体（Claude Code、Codex 或反重力）对话框';
const _needDesktop = '请先安装 T3 Code 桌面版';
const _pairedOption = 'zhidie-t3-paired';
const _elevatedNote = '知迭正以管理员身份运行，不能这样打开 T3 Code。请关掉知迭，用普通方式（不要「以管理员身份运行」）打开后再连接';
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

/// mainZhidieT3ConnectInfo; the login link and code are kept in memory only.
class _T3Connect {
  final String state, loginUrl, code, detail;
  // T3 listens on loopback only: this PC goes through Connect, no LAN pairing.
  final bool active;
  const _T3Connect(this.state, this.loginUrl, this.code, this.detail, this.active);

  static _T3Connect read(String id) {
    try {
      final json = jsonDecode(bind.mainZhidieT3ConnectInfo(id: id));
      if (json is Map<String, dynamic>) {
        String text(String key) => json[key] is String ? json[key] : '';
        return _T3Connect(text('state'), text('login_url'), text('code'),
            text('detail'), json['connect_active'] == true);
      }
    } catch (_) {}
    return const _T3Connect('unknown', '', '', '', false);
  }

  /// The state ZhidieT3PhoneView shows.
  String get view => switch (state) {
        'pending' => 'waiting',
        'on' => 'connected',
        'off' || 'disabled' || 'error' => state,
        _ => 'unknown',
      };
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
  final VoidCallback? onOpenServers;
  const ZhidieT3Panel({Key? key, required this.devices, this.onOpenServers}) : super(key: key);

  @override
  State<ZhidieT3Panel> createState() => _ZhidieT3PanelState();
}

class _ZhidieT3PanelState extends State<ZhidieT3Panel> {
  final _status = <String, _T3Status>{};
  final _autoStatusRequested = <String>{};
  final _openWhenDone = <String>{};
  final _notes = <String, String>{};
  final _links = <String, _T3Link>{};
  var _desktop = _T3Desktop.read();
  var _desktopNote = '';
  // id -> 'app' or 'browser': a pairing link is on its way and opens there.
  final _connecting = <String, String>{};
  final _results = <String, ZhidieT3Result>{};
  final _others = <String>{};
  final _phone = <String, _T3Connect>{};
  late final _paired = _readPaired();
  String? _connectAfterInstall;
  Timer? _poll;
  Timer? _tick;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance
        .addPostFrameCallback((_) => _readAll(autoStatus: true));
    _poll = Timer.periodic(const Duration(milliseconds: 1500),
        (_) => _readAll(autoStatus: true));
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

  void _readAll({bool autoStatus = false}) {
    if (!mounted) return;
    for (final device in widget.devices) {
      final previous = _status[device.id];
      final next = _T3Status.read(device.id);
      _status[device.id] = next;
      final wasConnectActive = _phone[device.id]?.active == true;
      _phone[device.id] = _T3Connect.read(device.id);
      final finished = previous != null && previous.busy && next.state == 'done';
      if (finished && _connecting.containsKey(device.id)) {
        _finishConnect(device.id, next.hasLink);
      } else if (finished && _openWhenDone.remove(device.id) && next.hasLink) {
        _showLink(device.id);
      } else if (next.state == 'failed') {
        _openWhenDone.remove(device.id);
        if (_connecting.remove(device.id) != null) {
          _results[device.id] = ZhidieT3Result.failed(
              next.error.isEmpty ? '连接失败，请稍后重试' : next.error);
        }
      }
      if (!wasConnectActive && _phone[device.id]?.active == true) {
        _results.remove(device.id);
      }
    }
    final installing = _desktop.busy;
    _desktop = _T3Desktop.read();
    if (installing && !_desktop.busy) {
      final id = _connectAfterInstall;
      _connectAfterInstall = null;
      if (id != null && _desktop.installed) {
        _connect(id);
      } else if (id != null) {
        _results[id] = ZhidieT3Result.failed(
            _desktop.error.isEmpty ? '本机 T3 Code 桌面版安装失败' : _desktop.error);
      }
    }
    if (autoStatus) _requestInitialStatus();
    setState(() {});
  }

  void _requestInitialStatus() {
    if (!ZhidieLanStatus.read().enabled) return;
    for (final device in widget.devices) {
      final state = _status[device.id]?.state;
      if (device.online != true || device.expired ||
          (state != 'idle' && state != 'unknown') ||
          !_autoStatusRequested.add(device.id)) continue;
      if (_start(device.id, 'status', readImmediately: false)) {
        _status[device.id] = _T3Status.read(device.id);
      }
    }
  }

  bool _start(String id, String action,
      {bool openAfter = false, bool readImmediately = true}) {
    final error = bind.mainZhidieT3Start(id: id, action: action);
    if (error.isNotEmpty) {
      setState(() => _notes[id] = error);
      return false;
    }
    _notes.remove(id);
    if (action != 'status') _links.remove(id);
    if (action == 'install' || action == 'uninstall') _setPaired(id, false);
    if (openAfter) {
      _openWhenDone.add(id);
    } else {
      _openWhenDone.remove(id);
    }
    if (readImmediately) _readAll();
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

  Set<String> _readPaired() {
    try {
      final ids = jsonDecode(bind.mainGetLocalOption(key: _pairedOption));
      if (ids is List) return ids.whereType<String>().toSet();
    } catch (_) {}
    return <String>{};
  }

  void _setPaired(String id, bool paired) {
    if (!(paired ? _paired.add(id) : _paired.remove(id))) return;
    bind.mainSetLocalOption(key: _pairedOption, value: jsonEncode(_paired.toList()));
  }

  /// One click: install the desktop app if needed, get a fresh pairing link
  /// and open it in the desktop app (or, for 'browser', in the browser).
  void _connect(String id, {String target = 'app'}) {
    if (_connecting.containsKey(id) || (target == 'app' && _desktop.busy)) return;
    if (zhidieProcessElevated()) {
      setState(() => _results[id] = const ZhidieT3Result.failed(_elevatedNote));
      return;
    }
    final cloud = (_status[id] ?? _T3Status.read(id)).version;
    if (target == 'app' && _desktop.mismatches(cloud)) {
      setState(() => _results[id] = const ZhidieT3Result.failed(
          '本机和云电脑的 T3 Code 版本不一致，先按上面的提示更新'));
      return;
    }
    if (target == 'app' && !_desktop.installed) {
      _results[id] = const ZhidieT3Result.working('需要安装本机 T3 Code 桌面版，正在安装…');
      _installDesktop(connectFor: id);
      return;
    }
    _results[id] = const ZhidieT3Result.working('正在获取配对码…');
    if (_start(id, 'pair')) {
      _connecting[id] = target;
    } else {
      _results.remove(id);
    }
    setState(() {});
  }

  void _finishConnect(String id, bool hasLink) {
    final target = _connecting.remove(id) ?? 'app';
    if (!hasLink) {
      _results[id] = const ZhidieT3Result.failed('没有拿到配对码，请重试');
      return;
    }
    if (zhidieProcessElevated()) {
      _results[id] = const ZhidieT3Result.failed(_elevatedNote);
      return;
    }
    final error = bind.mainZhidieT3OpenTarget(id: id, target: target);
    if (error.isNotEmpty) {
      if (error == _needDesktop) _desktop = _T3Desktop.read();
      _results[id] = ZhidieT3Result.failed(zhidieT3OpenError(error));
    } else if (target == 'app') {
      _setPaired(id, true);
      _results[id] = const ZhidieT3Result.ok(
          '已发送配对请求：本机 T3 Code 里出现这台云电脑就连好了；没出现请点「重新连接」');
    } else {
      _results[id] = const ZhidieT3Result.ok(
          '已在浏览器打开。改中文：设置 → 语言 → 中文（简体）');
    }
  }

  Future<void> _openApp(String id) async {
    if (zhidieProcessElevated()) {
      setState(() => _results[id] = const ZhidieT3Result.failed(_elevatedNote));
      return;
    }
    var opened = false;
    try {
      opened = await launchUrl(Uri.parse('t3code://'),
          mode: LaunchMode.externalApplication);
    } catch (_) {}
    if (!mounted) return;
    setState(() {
      if (opened) {
        _results.remove(id);
      } else {
        _results[id] = ZhidieT3Result.failed(
            (_phone[id] ?? _T3Connect.read(id)).active
                ? '打不开本机 T3 Code。请从开始菜单打开；还没装的话，先关闭手机连接，再点「一键连接本机 T3 Code」安装。'
                : '打不开本机 T3 Code。请从开始菜单打开，或点「重新连接」');
      }
    });
  }

  void _installDesktop({String? connectFor}) {
    // Elevated, the installer and the app it starts would run as admin.
    final error = zhidieProcessElevated()
        ? _elevatedNote : bind.mainZhidieT3DesktopInstall();
    setState(() {
      _desktopNote = error;
      _connectAfterInstall = error.isEmpty ? connectFor : null;
      if (error.isEmpty) {
        _desktop = _T3Desktop.read();
      } else if (connectFor != null) {
        _results[connectFor] = ZhidieT3Result.failed(error);
      }
    });
  }

  Future<void> _phoneOn(String id) async {
    if (!await zhidieT3ConfirmPhone(context) || !mounted) return;
    _runConnect(id, bind.mainZhidieT3ConnectOn(id: id));
  }

  Future<void> _phoneOff(String id) async {
    if (!await zhidieT3ConfirmPhoneOff(context) || !mounted) return;
    _runConnect(id, bind.mainZhidieT3ConnectOff(id: id));
  }

  void _runConnect(String id, String error) {
    setState(() {
      if (error.isEmpty) {
        _notes.remove(id);
      } else {
        _notes[id] = error;
      }
    });
    _readAll();
  }

  void _toggleOthers(String id, bool enabled) {
    setState(() => _others.contains(id) ? _others.remove(id) : _others.add(id));
    // The phone section sits in here: look up its state the first time.
    if (enabled && _others.contains(id) && (_phone[id]?.state ?? 'unknown') == 'unknown') {
      _runConnect(id, bind.mainZhidieT3ConnectStatus(id: id));
    }
  }

  Future<void> _copyLoginUrl(String url) async {
    await Clipboard.setData(ClipboardData(text: url));
    showToast('已复制登录链接');
  }

  Future<void> _copyLoginCode(String code) async {
    await Clipboard.setData(ClipboardData(text: code));
    showToast('已复制验证码');
  }

  Future<void> _copyLink(String id) async {
    final link = _T3Link.read(id);
    if (link == null || !link.live) {
      setState(() => _links.remove(id));
      showToast('配对链接已失效或地址无法核验，请重新生成');
      return;
    }
    setState(() => _links[id] = link);
    await Clipboard.setData(ClipboardData(text: link.url));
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
        content: Text('将从「${device.name}」删除 T3 Code 程序和配置：后台服务、防火墙规则和配对数据都会移除，'
            '删除后无法恢复。云电脑里的 Claude Code、Codex 和反重力（Antigravity）不受影响。'),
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
    final bridge = ZhidieBridge.instance;
    return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      Row(children: [
        Text('云端智能体', style: TextStyle(fontSize: 20,
            fontWeight: FontWeight.w700, color: ZhidieColors.text(context))),
        const SizedBox(width: 8),
        Text('基于 T3 Code · 选装', style: TextStyle(fontSize: 12, color: sub)),
        const Spacer(),
        AnimatedBuilder(animation: bridge, builder: (context, _) {
          if (bridge.status.hasRunningBackgroundTasks) {
            return OutlinedButton.icon(
              onPressed: () async {
                if (!await zhidieConfirm(context, title: '关闭全部本机桥？',
                    text: '所有后台任务将立即停止，所有本机桥令牌将作废。要再用本机桥，请重新授权。',
                    action: '全部关闭')) return;
                final error = bind.mainZhidieBridgeStopAll();
                showToast(error.isEmpty ? '后台任务已停止，全部本机桥已关闭' : error);
              },
              style: _dangerStyle,
              icon: const Icon(Icons.power_settings_new_rounded, size: 16),
              label: const Text('关闭全部本机桥'),
            );
          }
          return ZhidieStopAllBridgesButton(
            interval: const Duration(milliseconds: 1500),
            onPressed: () async {
              final error = await zhidieStopAllBridges(context);
              if (error == null) return;
              showToast(error.isEmpty ? '令牌已作废，本机桥正在关闭；要再用请重新授权' : error);
            },
            style: _dangerStyle,
          );
        }),
      ]),
      const SizedBox(height: 6),
      Text('在本机使用云电脑上的 Claude Code、Codex 或反重力（Antigravity）智能体。智能体在云电脑上运行，'
          '用的是你自己的 AI 账号。需要先开启虚拟局域网，并登录云电脑桌面。',
          style: TextStyle(fontSize: 12.5, height: 1.6, color: sub)),
      const Text(kZhidieBridgeDataNote, style: TextStyle(
          fontSize: 12.5, height: 1.6, color: ZhidieColors.orange)),
      Align(alignment: Alignment.centerLeft, child: TextButton.icon(
        onPressed: () => showDialog<void>(
            context: context, builder: (_) => const ZhidieLanDialog()),
        icon: const Icon(Icons.lan_outlined, size: 16),
        label: const Text('虚拟局域网设置'))),
      const SizedBox(height: 8),
      AnimatedBuilder(animation: bridge, builder: (context, _) {
        final status = bridge.status;
        if (status.backgroundTasks.isEmpty && !(status.on && status.write)) {
          return const SizedBox.shrink();
        }
        return Padding(
          padding: const EdgeInsets.only(bottom: 12),
          child: ZhidieBackgroundTasksView(
            tasks: status.backgroundTasks,
            onStop: (id) {
              final error = bridge.stopBackground(id);
              if (error.isNotEmpty) showToast(error);
            },
            onAudit: () => showZhidieBridgeAudit(context),
          ),
        );
      }),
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
    final phone = _phone[device.id] ?? _T3Connect.read(device.id);
    final phoneBusy = busy && status.action.startsWith('connect-');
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
          ZhidieBridgeTokenPanel(deviceId: device.id,
              onError: (error) => setState(() => _notes[device.id] = error)),
        if (installed && widget.onOpenServers != null)
          Align(alignment: Alignment.centerLeft, child: TextButton.icon(
            onPressed: widget.onOpenServers,
            icon: const Icon(Icons.dns_outlined, size: 16),
            label: const Text('让智能体操作服务器：在「服务器直连」里添加'))),
        if (installed && widget.onOpenServers == null)
          ZhidieSshServers(deviceId: device.id,
              enabled: enabled && device.online == true),
        if (installed) ...[
          const SizedBox(height: 10),
          ZhidieT3ConnectView(
            connectActive: phone.active,
            paired: _paired.contains(device.id),
            working: _connecting.containsKey(device.id) ||
                _connectAfterInstall == device.id,
            desktopBusy: _desktop.busy,
            desktopLabel: _desktop.state == 'downloading'
                ? '正在下载本机 T3 Code ${_desktop.progress}%' : '正在安装本机 T3 Code…',
            result: _results[device.id],
            onConnect: enabled ? () => _connect(device.id) : null,
            onOpenApp: () => _openApp(device.id),
            onBrowser: enabled ? () => _connect(device.id, target: 'browser') : null,
          ),
          ZhidieT3OthersView(
            connectActive: phone.active,
            phone: ZhidieT3PhoneView(
              state: phoneBusy && status.action == 'connect-status' ? 'checking' : phone.view,
              active: phone.active,
              offline: device.online != true,
              loginUrl: phone.loginUrl, code: phone.code,
              error: phone.state == 'error' || phone.state == 'unknown' ? phone.detail : '',
              busy: phoneBusy,
              onEnable: enabled && device.online == true ? () => _phoneOn(device.id) : null,
              onDisable: enabled && device.online == true ? () => _phoneOff(device.id) : null,
              onRefresh: enabled && device.online == true
                  ? () => _runConnect(device.id, bind.mainZhidieT3ConnectStatus(id: device.id))
                  : null,
              onCopyUrl: phone.loginUrl.isEmpty ? null : () => _copyLoginUrl(phone.loginUrl),
              onOpenUrl: phone.loginUrl.isEmpty ? null : () => launchUrl(
                  Uri.parse(phone.loginUrl), mode: LaunchMode.externalApplication),
              onCopyCode: phone.code.isEmpty ? null : () => _copyLoginCode(phone.code)),
            expanded: _others.contains(device.id),
            onToggle: () => _toggleOthers(device.id, enabled && device.online == true),
            url: link?.url,
            state: link == null ? '' : _linkState(link),
            live: link?.live == true,
            onCopy: link?.live == true ? () => _copyLink(device.id) : null,
            onNew: enabled ? () => _start(device.id, 'pair', openAfter: true) : null,
          ),
        ],
        Wrap(children: [
          action(installed ? '重新安装' : '安装', enabled ? () {
            if (_start(device.id, 'install')) {
              _connecting[device.id] = 'app';
              _results[device.id] = const ZhidieT3Result.working(
                  '正在安装云电脑 T3 Code，装好后自动连接本机');
            }
          } : null, primary: !installed),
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
          : desktop.error == '桌面版安装失败' ||
              desktop.error.startsWith('T3 Code 命令失败：安装本机 T3 Code 桌面版（退出码 ')
              ? '${desktop.error}。请先关闭 T3 Code 再重试'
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

  String _linkState(_T3Link link) {
    if (link.used) return '已使用';
    if (!link.live) return '已过期';
    final left = link.left;
    return '${left.inMinutes}:${(left.inSeconds % 60).toString().padLeft(2, '0')} 后过期';
  }
}

/// What came of the last connect attempt for one cloud PC.
class ZhidieT3Result {
  final bool? ok; // null while still working
  final String text;
  const ZhidieT3Result.ok(this.text) : ok = true;
  const ZhidieT3Result.failed(this.text) : ok = false;
  const ZhidieT3Result.working(this.text) : ok = null;
}

/// Turns an open failure into something the customer can act on; never empty.
String zhidieT3OpenError(String error) => switch (error) {
      '' => '打开失败，请重试',
      '无法打开配对链接' => '打不开本机 T3 Code：系统没有响应 t3code 链接。'
          '请重新安装桌面版，或点「不装软件，用浏览器打开」',
      _needDesktop => '需要安装本机 T3 Code 桌面版',
      _ => error,
    };

/// This PC's connection to one cloud PC's T3 Code.
class ZhidieT3ConnectView extends StatelessWidget {
  final bool paired, working, desktopBusy;
  final String desktopLabel;
  final ZhidieT3Result? result;
  final VoidCallback? onConnect, onOpenApp, onBrowser;
  /// 手机连接 is on: T3 listens on loopback only, so this PC reaches it
  /// through T3 Connect too and LAN pairing is paused.
  final bool connectActive;
  const ZhidieT3ConnectView({Key? key, required this.paired,
      this.working = false, this.desktopBusy = false, this.desktopLabel = '',
      this.result, this.onConnect, this.onOpenApp, this.onBrowser,
      this.connectActive = false})
      : super(key: key);

  @override
  Widget build(BuildContext context) {
    final sub = ZhidieColors.subText(context);
    final dark = ZhidieColors.isDark(context);
    final busy = working || desktopBusy;
    final r = result;
    final Widget primary;
    if (connectActive) {
      primary = FilledButton.icon(onPressed: busy ? null : onOpenApp,
          icon: const Icon(Icons.open_in_new_rounded, size: 16),
          label: const Text('打开 T3 Code'));
    } else if (busy) {
      primary = FilledButton.icon(onPressed: null,
          icon: const SizedBox(width: 14, height: 14,
              child: CircularProgressIndicator(strokeWidth: 2)),
          label: Text(desktopBusy ? desktopLabel : '正在连接…'));
    } else if (paired) {
      primary = FilledButton.icon(onPressed: onOpenApp,
          icon: const Icon(Icons.open_in_new_rounded, size: 16),
          label: const Text('打开 T3 Code'));
    } else {
      primary = FilledButton.icon(onPressed: onConnect,
          icon: const Icon(Icons.link_rounded, size: 16),
          label: const Text('一键连接本机 T3 Code'));
    }
    return Container(
      padding: const EdgeInsets.fromLTRB(14, 12, 14, 12),
      decoration: BoxDecoration(
        color: Colors.white.withOpacity(dark ? 0.06 : 0.55),
        borderRadius: BorderRadius.circular(14),
        border: Border.all(color: Colors.white.withOpacity(dark ? 0.12 : 0.95)),
      ),
      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Row(children: [
          Icon(Icons.laptop_windows_rounded, size: 18,
              color: ZhidieColors.accent(context)),
          const SizedBox(width: 8),
          Text('本机 T3 Code', style: TextStyle(fontSize: 13.5,
              fontWeight: FontWeight.w600, color: ZhidieColors.text(context))),
          const SizedBox(width: 10),
          if (connectActive)
            _Tag('手机连接模式', ZhidieColors.accent(context))
          else if (paired)
            const _Tag('已发送配对', ZhidieColors.onlineText)
          else
            _Tag('未连接', sub),
        ]),
        const SizedBox(height: 4),
        Text(connectActive
            ? '手机连接开启中，局域网直连已暂停。打开本机 T3 Code，登录同一个 T3 账号就能看到这台云电脑。'
            : paired
            ? '在本机的 T3 Code 里直接使用这台云电脑上的智能体。'
            : '自动装好本机 T3 Code 桌面版，并和这台云电脑配对。',
            style: TextStyle(fontSize: 12, color: sub)),
        if (r != null) ...[
          const SizedBox(height: 6),
          Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Padding(padding: const EdgeInsets.only(top: 1), child: Icon(
                r.ok == true ? Icons.check_circle_rounded
                    : r.ok == false ? Icons.error_outline_rounded
                    : Icons.hourglass_top_rounded,
                size: 15, color: r.ok == true ? ZhidieColors.onlineText
                    : r.ok == false ? ZhidieColors.danger : sub)),
            const SizedBox(width: 6),
            Expanded(child: SelectableText(r.text, style: TextStyle(fontSize: 12.5,
                color: r.ok == true ? ZhidieColors.onlineText
                    : r.ok == false ? ZhidieColors.danger : sub))),
          ]),
        ],
        const SizedBox(height: 10),
        Wrap(spacing: 8, runSpacing: 6, crossAxisAlignment: WrapCrossAlignment.center,
            children: [
          primary,
          if (paired && !busy && !connectActive)
            OutlinedButton(onPressed: onConnect, child: const Text('重新连接')),
          if (!connectActive)
            TextButton(onPressed: working ? null : onBrowser,
                child: const Text('不装软件，用浏览器打开')),
        ]),
      ]),
    );
  }
}

class _Tag extends StatelessWidget {
  final String text;
  final Color color;
  const _Tag(this.text, this.color);
  @override
  Widget build(BuildContext context) => Container(
        padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 2),
        decoration: BoxDecoration(color: color.withOpacity(.12),
            borderRadius: BorderRadius.circular(20)),
        child: Text(text, style: TextStyle(fontSize: 11.5, color: color,
            fontWeight: FontWeight.w600)),
      );
}

/// Collapsed: pair another PC that runs 知迭 with the virtual LAN on.
class ZhidieT3OthersView extends StatelessWidget {
  final bool expanded, live;
  final VoidCallback onToggle;
  final String? url;
  final String state;
  final VoidCallback? onCopy, onNew;
  final Widget? phone; // ZhidieT3PhoneView once the backend can switch it
  final bool connectActive; // LAN pairing is paused while 手机连接 is on
  const ZhidieT3OthersView({Key? key, required this.expanded,
      required this.onToggle, this.url, this.state = '', this.live = false,
      this.onCopy, this.onNew, this.phone, this.connectActive = false})
      : super(key: key);

  @override
  Widget build(BuildContext context) {
    final sub = ZhidieColors.subText(context);
    final link = url;
    return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      TextButton.icon(
        onPressed: onToggle,
        style: TextButton.styleFrom(foregroundColor: sub,
            padding: const EdgeInsets.symmetric(horizontal: 4)),
        icon: Icon(expanded ? Icons.expand_less_rounded : Icons.expand_more_rounded,
            size: 18),
        label: Text(phone != null ? '手机连接 / 其他电脑扫码' : '其他设备连接（扫码）'),
      ),
      if (expanded && connectActive) Padding(
        padding: const EdgeInsets.only(left: 8, bottom: 4),
        child: Text('手机连接开启期间，局域网扫码配对已暂停；关闭手机连接后恢复。',
            style: TextStyle(fontSize: 12, height: 1.55, color: sub)),
      ),
      if (expanded && !connectActive) Padding(
        padding: const EdgeInsets.only(left: 8, bottom: 4),
        child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
          if (link != null) ...[
            Stack(children: [
              Container(
                padding: const EdgeInsets.all(6),
                decoration: BoxDecoration(color: Colors.white,
                    borderRadius: BorderRadius.circular(10)),
                child: QrImageView(data: link, version: QrVersions.auto,
                    size: 108, backgroundColor: Colors.white, gapless: false),
              ),
              if (!live)
                Positioned.fill(child: Container(
                  alignment: Alignment.center,
                  decoration: BoxDecoration(color: Colors.white.withOpacity(0.88),
                      borderRadius: BorderRadius.circular(10)),
                  child: Text(state, style: const TextStyle(
                      fontSize: 13, color: ZhidieColors.muted)),
                )),
            ]),
            const SizedBox(width: 14),
          ],
          Expanded(child: Column(crossAxisAlignment: CrossAxisAlignment.start,
              children: [
            Text('仅限已加入知迭虚拟局域网的设备，比如另一台装了知迭、开着虚拟局域网的电脑：'
                '在那台电脑的 T3 Code 里扫码或粘贴链接即可配对。'
                '${phone == null ? '手机暂不支持。' : '手机请用下面的「手机连接」。'}',
                style: TextStyle(fontSize: 12, height: 1.55, color: sub)),
            if (link != null && live) ...[
              const SizedBox(height: 6),
              Text('配对码 $state，只能用一次', style: TextStyle(fontSize: 12, color: sub)),
            ],
            const SizedBox(height: 6),
            Wrap(spacing: 8, children: [
              if (link != null)
                OutlinedButton.icon(onPressed: onCopy,
                    icon: const Icon(Icons.copy_rounded, size: 14),
                    label: const Text('复制链接')),
              OutlinedButton(onPressed: onNew, child: Text(
                  link == null ? '生成配对码' : '生成新的配对码')),
            ]),
          ])),
        ]),
      ),
      if (expanded && phone != null) Padding(
          padding: const EdgeInsets.only(left: 8, top: 10), child: phone),
    ]);
  }
}

const kZhidieT3ConnectNote = '• 手机和这台云电脑登录同一个 T3 Connect 账号（免费）。\n'
    '• 开启期间，局域网直连暂停：电脑上的 T3 Code 也要登录同一个 T3 账号。关闭后恢复知迭局域网直连。\n'
    '• 会话内容经过 Cloudflare 的隧道，不是端到端加密；登录和配对经过 T3 的服务器。\n'
    '• 退租前请在 T3 账号里移除这台云电脑，或请客服协助。';

/// connect-off signs this cloud PC out of the customer's T3 account.
Future<bool> zhidieT3ConfirmPhoneOff(BuildContext context) async {
  final ok = await showDialog<bool>(
    context: context,
    barrierColor: zhidieDialogBarrierColor(Colors.black54),
    builder: (context) => zhidieDialogBlur(AlertDialog(
      title: const Text('关闭手机连接？'),
      content: const SizedBox(width: 420, child: Text(
          '将退出这台云电脑上的 T3 账号登录并解除关联，手机就连不上了；电脑端恢复知迭局域网直连。之后要再用需要重新登录。',
          style: TextStyle(fontSize: 13.5, height: 1.6))),
      actions: [
        OutlinedButton(onPressed: () => Navigator.of(context).pop(false),
            child: const Text('取消')),
        OutlinedButton(onPressed: () => Navigator.of(context).pop(true),
            style: _dangerStyle, child: const Text('关闭并退出登录')),
      ],
    )),
  );
  return ok == true;
}

Future<bool> zhidieT3ConfirmPhone(BuildContext context) async {
  final ok = await showDialog<bool>(
    context: context,
    barrierColor: zhidieDialogBarrierColor(Colors.black54),
    builder: (context) => zhidieDialogBlur(AlertDialog(
      title: const Text('开启手机连接？'),
      content: const SizedBox(width: 420, child: Text(kZhidieT3ConnectNote,
          style: TextStyle(fontSize: 13.5, height: 1.6))),
      actions: [
        OutlinedButton(onPressed: () => Navigator.of(context).pop(false),
            child: const Text('取消')),
        FilledButton(onPressed: () => Navigator.of(context).pop(true),
            child: const Text('已知晓，开启')),
      ],
    )),
  );
  return ok == true;
}

/// 手机连接 through T3 Connect: off by default; state is off, waiting (for
/// the customer to sign in with the code) or connected.
class ZhidieT3PhoneView extends StatelessWidget {
  /// off, waiting, connected, disabled (off but the account is still
  /// linked), error, checking or unknown.
  final String state;
  final String loginUrl, code, error;
  final bool busy;
  final bool offline;
  /// connect_active: T3 is loopback-only, so turning it off is what's offered.
  final bool active;
  final VoidCallback? onEnable, onDisable, onCopyUrl, onOpenUrl, onCopyCode, onRefresh;
  const ZhidieT3PhoneView({Key? key, required this.state, this.loginUrl = '',
      this.code = '', this.error = '', this.busy = false, this.active = false,
      this.offline = false, this.onEnable, this.onDisable, this.onCopyUrl,
      this.onOpenUrl, this.onCopyCode, this.onRefresh})
      : super(key: key);

  @override
  Widget build(BuildContext context) {
    final sub = ZhidieColors.subText(context);
    final text = ZhidieColors.text(context);
    final (label, color) = switch (state) {
      'waiting' => ('等待登录', ZhidieColors.orange),
      'connected' => ('已开启', ZhidieColors.onlineText),
      'disabled' => ('已关闭（未解绑）', ZhidieColors.orange),
      'error' => ('出错', ZhidieColors.danger),
      'checking' => ('正在查询…', sub),
      'unknown' => ('状态未知', sub),
      _ => ('未开启', sub),
    };
    final canDisable = active || const ['waiting', 'connected', 'disabled'].contains(state);
    final canEnable = !active && const ['off', '', 'disabled', 'error'].contains(state);
    final disableLabel = switch (state) {
      'disabled' => '退出并解绑',
      'waiting' => '取消开启',
      _ => '关闭手机连接',
    };
    return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      Row(children: [
        Icon(Icons.smartphone_rounded, size: 17, color: ZhidieColors.accent(context)),
        const SizedBox(width: 6),
        Text('手机连接（T3 Connect）', style: TextStyle(fontSize: 13,
            fontWeight: FontWeight.w600, color: text)),
        const SizedBox(width: 8),
        _Tag(label, color),
      ]),
      const SizedBox(height: 4),
      Text('手机 App：在 App Store 或 Google Play 搜索「T3 Code」，安装官方版。',
          style: TextStyle(fontSize: 12, height: 1.55, color: sub)),
      if (state == 'waiting') ...[
        const SizedBox(height: 8),
        Text('在任意设备打开下面的链接，登录你的 T3 Connect 账号，按提示输入验证码。'
            '验证码 15 分钟内有效，过期请点「取消开启」后重新开启。',
            style: TextStyle(fontSize: 12, height: 1.55, color: sub)),
        const SizedBox(height: 6),
        Row(children: [
          Flexible(child: SelectableText(loginUrl, maxLines: 1,
              style: TextStyle(fontSize: 12, fontFamily: 'Consolas', color: text))),
          TextButton.icon(onPressed: onOpenUrl,
              icon: const Icon(Icons.open_in_new_rounded, size: 14),
              label: const Text('打开链接')),
          TextButton.icon(onPressed: onCopyUrl,
              icon: const Icon(Icons.copy_rounded, size: 14),
              label: const Text('复制')),
        ]),
        Row(children: [
          Text('验证码', style: TextStyle(fontSize: 12, color: sub)),
          const SizedBox(width: 10),
          SelectableText(code, style: TextStyle(fontSize: 18, letterSpacing: 2,
              fontWeight: FontWeight.w700, fontFamily: 'Consolas', color: text)),
          TextButton.icon(onPressed: onCopyCode,
              icon: const Icon(Icons.copy_rounded, size: 14),
              label: const Text('复制验证码')),
        ]),
      ],
      if (state == 'disabled') ...[
        const SizedBox(height: 4),
        Text('手机连接已关闭，但这台云电脑仍登录着你的 T3 Connect 账号。'
            '点「退出并解绑」会退出登录并解除关联。',
            style: TextStyle(fontSize: 12, height: 1.55, color: sub)),
      ],
      if (state == 'connected') ...[
        const SizedBox(height: 4),
        Text('手机上的 T3 Code 登录同一个账号后，就能看到这台云电脑。',
            style: TextStyle(fontSize: 12, height: 1.55, color: sub)),
      ],
      if (error.isNotEmpty) ...[
        const SizedBox(height: 4),
        SelectableText(error, style: const TextStyle(
            fontSize: 12, color: ZhidieColors.danger)),
      ],
      if (offline) ...[
        const SizedBox(height: 4),
        Text('云电脑离线，暂时不能开关手机连接。',
            style: TextStyle(fontSize: 12, height: 1.55, color: sub)),
      ],
      const SizedBox(height: 6),
      Wrap(spacing: 8, runSpacing: 6, children: [
        if (canEnable)
          OutlinedButton(onPressed: busy ? null : onEnable,
              child: Text(busy ? '请稍候…' : '开启手机连接')),
        if (canDisable)
          OutlinedButton(onPressed: busy ? null : onDisable, style: _dangerStyle,
              child: Text(busy ? '请稍候…' : disableLabel)),
        if (state == 'unknown' || state == 'error' || state == 'checking')
          TextButton(onPressed: busy ? null : onRefresh, child: const Text('查询状态')),
      ]),
    ]);
  }
}

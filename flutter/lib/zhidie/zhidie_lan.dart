import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';

import '../common.dart';
import '../models/platform_model.dart';
import '../utils/http_service.dart' as http;
import 'zhidie_platform.dart';
import 'zhidie_clipboard.dart';
import 'zhidie_error.dart';
import 'zhidie_theme.dart';
import 'zhidie_glass.dart';
import 'zhidie_dialog_style.dart';

// Windows uses the existing service. Mac hands the same one-shot option to its LAN daemon.
const _kComponent = 'zhidie-lan-component';
const _kResult = 'zhidie-lan-result';
const _kOptLan = 'zhidie-lan';
const _kOptAuth = 'zhidie-lan-auth';
const _kOptStatus = 'zhidie-lan-status';
final _lanSwitchChanges = ValueNotifier(0);
Listenable get zhidieLanSwitchChanges => _lanSwitchChanges;

bool get _macComponentInstalled =>
    zhidieMacClient && bind.mainGetOptionSync(key: _kComponent) == 'Y';

Future<String> _macComponent(String action) async {
  await bind.mainSetOption(key: _kComponent, value: action);
  final result = bind.mainGetOptionSync(key: _kResult);
  if (result.isEmpty) return '';
  if (result == 'cancelled') return '已取消管理员授权';
  if (action == 'uninstall') return '卸载局域网组件失败，请重试';
  if (action == 'stop') return '无法确认局域网已关闭，请重试或卸载局域网组件';
  return '无法启动局域网组件，请检查应用是否已安装到“应用程序”文件夹';
}

Future<void> _setLanEnabled(bool enabled) async {
  await bind.mainSetOption(key: _kOptLan, value: enabled ? 'Y' : '');
  _lanSwitchChanges.value++;
  if (!enabled) await bind.mainSetOption(key: _kOptAuth, value: '');
}

typedef _LanAccount = (String, String);

_LanAccount get _lanAccount => (gFFI.userModel.userName.value,
    bind.mainGetLocalOption(key: 'access_token'));
int _joinGeneration = 0;
Future<void>? _joining;
({_LanAccount account, int generation, DateTime started})? _lastJoin;
String _joinError = '';

bool get _currentJoin => _lastJoin?.generation == _joinGeneration &&
    _lastJoin?.account == _lanAccount;

bool get _canUseLan => !zhidieLanSupported || bind.isIncomingOnly() ||
    bind.isDisableAccount() || gFFI.userModel.isLogin;

Future<void> zhidieStopLoggedOutCustomerLan() async {
  if (zhidieMacClient && gFFI.userModel.isLogin && _macComponentInstalled &&
      bind.mainGetOptionSync(key: _kOptLan) == 'Y') {
    final account = _lanAccount;
    final changed = bind.mainGetOptionSync(key: 'zhidie-lan-account-changed') == 'Y';
    if (changed) {
      _joinGeneration++;
      if ((await _macComponent('stop')).isNotEmpty || account != _lanAccount) return;
    }
    if (changed || const ['Stopped', 'NeedsLogin'].contains(ZhidieLanStatus.read().state)) {
      await _join(automatic: true);
    }
    return;
  }
  if (!zhidieLanSupported || bind.isIncomingOnly() || bind.isDisableAccount() ||
      gFFI.userModel.isLogin ||
      bind.mainGetLocalOption(key: 'access_token').isNotEmpty) return;
  _joinGeneration++;
  await _setLanEnabled(false);
  if (_macComponentInstalled) await _macComponent('stop');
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
  final bool conflict;
  ZhidieLanStatus(this.state, this.ip, this.msg, this.peers, {this.conflict = false});

  static ZhidieLanStatus read() {
    if (!_canUseLan) return ZhidieLanStatus('', '', '', []);
    try {
      final raw = bind.mainGetOptionSync(key: _kOptStatus);
      if (raw.isEmpty) return ZhidieLanStatus('', '', '', []);
      final v = jsonDecode(raw);
      return ZhidieLanStatus(
        v['state'] ?? '',
        v['ip'] ?? '',
        v['msg'] ?? '',
        [
          for (final p in (v['peers'] as List? ?? []))
            ZhidieLanPeer(p['name'] ?? '', p['ip'] ?? '', p['online'] == true)
        ],
        conflict: v['conflict'] == true,
      );
    } catch (_) {
      return ZhidieLanStatus('', '', '', []);
    }
  }

  bool get enabled => _canUseLan && bind.mainGetOptionSync(key: _kOptLan) == 'Y';
  bool get running => state == 'Running';

  // Capture the displayed line: enabled reads a live option, even on the old status.
  late final String _hostLine = !enabled
      ? '局域网：未加入'
      : running && ip.isNotEmpty ? '局域网：$ip' : '局域网：$label';

  String get label {
    if (!enabled) return '未开启';
    switch (state) {
      case 'Running':
        return '已连接';
      case 'Error':
        if (msg.contains('虚拟网卡创建失败')) {
          return '虚拟网卡创建失败，请关闭其他局域网软件后重试';
        }
        if (msg.contains('代理软件的 TUN 模式')) {
          return '代理软件可能影响连接，请关闭代理后重试';
        }
        return zhidieError(msg, fallback: '虚拟局域网连接异常，请重新开启');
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
      final next = ZhidieLanStatus.read();
      if (widget is! ZhidieLanHostLine || next._hostLine != lan._hostLine) {
        setState(() => lan = next);
      }
      if (next.state != 'NeedsLogin' || !next.enabled ||
          bind.isIncomingOnly() || !gFFI.userModel.isLogin) return;
      await _join(automatic: true);
      if (mounted) setState(() => lan = ZhidieLanStatus.read());
    });
  }

  @override
  void dispose() {
    _lanTimer?.cancel();
    super.dispose();
  }
}

Future<void> _join({bool automatic = false}) async {
  final account = _lanAccount;
  final generation = _joinGeneration;
  bool isCurrent() => _canUseLan && account == _lanAccount &&
      generation == _joinGeneration && bind.mainGetOptionSync(key: _kOptLan) == 'Y';

  final pending = _joining;
  if (pending != null) {
    if (automatic || _currentJoin) return;
    // The Rust HTTP bridge keys in-flight requests by URL.
    await pending;
  }
  if (_joining != null || !isCurrent()) return;
  final now = DateTime.now();
  if (automatic && _currentJoin &&
      now.difference(_lastJoin!.started) < const Duration(minutes: 5)) return;
  _lastJoin = (account: account, generation: generation, started: now);
  _joinError = '';

  Future<void> request() async {
    try {
      final api = await bind.mainGetApiServer();
      if (!isCurrent()) return;
      final resp = await http.post(Uri.parse('$api/zhidie/lan/join'),
          headers: {'Authorization': 'Bearer ${account.$2}',
            'Content-Type': 'application/json'},
          body: jsonEncode({'hostname': Platform.localHostname}));
      if (!isCurrent()) return;
      final Map<String, dynamic> body = jsonDecode(utf8.decode(resp.bodyBytes));
      if (resp.statusCode == 200 && body['error'] == null) {
        await bind.mainSetOption(key: _kOptAuth, value: jsonEncode(body));
        if (zhidieMacClient && isCurrent() &&
            bind.mainGetOptionSync(key: _kResult).isNotEmpty) {
          _joinError = '无法加入虚拟局域网，请稍后重试';
        }
      } else {
        _joinError = body['error'] == '虚拟局域网暂未开通'
            ? '虚拟局域网暂未开通，请联系客服'
            : zhidieError(body['error'], fallback: '无法加入虚拟局域网，请稍后重试');
      }
    } catch (_) {
      if (isCurrent()) _joinError = '无法连接平台，请检查网络后重试';
    }
  }

  _joining = request();
  try {
    await _joining;
  } finally {
    _joining = null;
  }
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
            : ZhidieColors.warning(context);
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
  bool _writingOption = false;
  String _error = '';

  Future<void> _toggle(bool on) async {
    if (!_canUseLan || _writingOption) return;
    final generation = ++_joinGeneration;
    final account = zhidieMacClient ? _lanAccount : null;
    setState(() {
      _writingOption = true;
      _error = '';
    });
    try {
      if (on && zhidieMacClient) {
        _error = await _macComponent('install');
        if (generation != _joinGeneration || account != _lanAccount || !_canUseLan) {
          _error = '账号已切换，请重新开启';
        }
      }
      if (_error.isEmpty) await _setLanEnabled(on);
      if (!on && _macComponentInstalled) _error = await _macComponent('stop');
    } catch (_) {
      _error = '无法保存局域网设置，请重试';
    }
    if (mounted) {
      setState(() {
        _writingOption = false;
        lan = ZhidieLanStatus.read();
      });
    }
    if (on && _error.isEmpty) {
      await _join();
      if (mounted) setState(() => lan = ZhidieLanStatus.read());
    }
  }

  Future<void> _uninstall() async {
    if (_writingOption) return;
    setState(() => _writingOption = true);
    try {
      _error = await _macComponent('uninstall');
      if (_error.isEmpty) {
        _joinGeneration++;
        await _setLanEnabled(false);
      }
    } catch (_) {
      _error = '卸载局域网组件失败，请重试';
    }
    if (mounted) {
      setState(() {
        _writingOption = false;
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
      onTap: () => zhidieCopyText(context, ip, '已复制 $ip'),
      child: Row(mainAxisSize: MainAxisSize.min, children: [
        SelectableText(ip, style: const TextStyle(
            fontFamily: 'Consolas', fontSize: 14, height: 1.4)),
        const SizedBox(width: 10),
        Icon(Icons.copy, size: 16, color: ZhidieColors.accentText(context)),
      ]),
    );
  }

  @override
  Widget build(BuildContext context) {
    final installed = bind.mainIsInstalled();
    final on = lan.enabled;
    final joinFailed = on && !lan.running && _currentJoin && _joinError.isNotEmpty;
    final error = _error.isNotEmpty ? _error : joinFailed ? _joinError : '';
    final accent = ZhidieColors.accent(context);
    final state = !installed
        ? '待安装'
        : !on
            ? '未加入'
            : lan.running
                ? '已连接'
                : joinFailed ? '加入失败' : lan.state == 'Error'
                    ? '连接异常'
                    : '连接中';
    final stateColor = installed && on && lan.running
        ? ZhidieColors.positiveText(context)
        : ZhidieColors.caption(context);
    return zhidieDialogBlur(AlertDialog(
      scrollable: true,
      titlePadding: const EdgeInsets.fromLTRB(24, 24, 24, 0),
      contentPadding: const EdgeInsets.symmetric(horizontal: 24, vertical: 20),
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
              style: TextStyle(fontSize: 12, fontWeight: FontWeight.w600, color: stateColor)),
        ),
      ]),
      content: SizedBox(
        width: 440,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            ZhidieFrost(radius: 12, child: Padding(
              padding: const EdgeInsets.fromLTRB(16, 12, 8, 12),
              child: Row(children: [
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text('加入虚拟局域网',
                          style: Theme.of(context).textTheme.titleSmall),
                      const SizedBox(height: 4),
                      Text(installed ? '让本机与云电脑安全互通' : '安装后可开启，设备仅对自己可见',
                          style: TextStyle(fontSize: 13, color: ZhidieColors.caption(context))),
                    ],
                  ),
                ),
                if (_writingOption || (on && _currentJoin && _joining != null))
                  const SizedBox(
                    width: 16,
                    height: 16,
                    child: CircularProgressIndicator(strokeWidth: 2),
                  ),
                Switch(
                  value: on,
                  onChanged: (!installed || !_canUseLan || _writingOption) ? null : _toggle,
                ),
              ]),
            )),
            const SizedBox(height: 16),
            Text(
              '开启后，本机和分配给你的云电脑在同一个局域网里，可以用下面的地址访问共享文件夹、'
              '远程桌面或游戏联机。只有你自己的设备之间能互相访问。',
              style: TextStyle(fontSize: 14, height: 1.6, color: ZhidieColors.text(context)),
            ),
            if (zhidieMacClient && installed) ...[
              const SizedBox(height: 12),
              if (!_macComponentInstalled)
                const Text('首次开启时，macOS 会要求输入管理员密码以安装虚拟局域网组件。'),
              if (lan.conflict)
                const Text('检测到其他组网软件正在运行，可能与虚拟局域网冲突，建议先退出。'),
              if (_macComponentInstalled)
                TextButton(
                  onPressed: _writingOption || on ? null : _uninstall,
                  child: Text(on ? '请先关闭虚拟局域网再卸载组件' : '卸载局域网组件'),
                ),
            ],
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
              Text(zhidieBrandedTray && !bind.isIncomingOnly()
                  ? '我的设备（托盘仅显示本机和云电脑的地址）' : '我的设备',
                  style: Theme.of(context).textTheme.titleSmall),
              const SizedBox(height: 12),
              ZhidieFrost(radius: 12,
                child: Column(children: [
                  if (on && lan.ip.isNotEmpty)
                    _deviceRow('本机', lan.ip, lan.running),
                  if (on && lan.running)
                    for (final p in lan.peers) ...[
                      Divider(height: 1, indent: 16, endIndent: 16,
                          color: ZhidieColors.isDark(context)
                              ? ZhidieColors.darkDivider
                              : ZhidieColors.text(context).withOpacity(.10)),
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
                                      ? (joinFailed ? '未加入虚拟局域网' : lan.label)
                                      : '暂时没有其他设备',
                              style: Theme.of(context).textTheme.bodySmall),
                        ),
                      ]),
                    ),
                ]),
              ),
            ],
            if (error.isNotEmpty) ...[
              const SizedBox(height: 12),
              Text(error,
                  style: TextStyle(
                      fontSize: 13, color: ZhidieColors.dangerText(context))),
            ],
          ],
        ),
      ),
      actions: [
        if (installed && joinFailed)
          TextButton(
            onPressed: _writingOption || _joining != null ? null : () async {
              final request = _join();
              setState(() {});
              await request;
              if (mounted) setState(() => lan = ZhidieLanStatus.read());
            },
            child: const Text('立即重试'),
          ),
        OutlinedButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('关闭'),
        ),
      ],
    ));
  }

  Widget _deviceRow(String name, String ip, bool online) {
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 12),
      child: Row(children: [
        Icon(Icons.circle,
            size: 8,
            color: ZhidieColors.statusDot(context, online)),
        const SizedBox(width: 12),
        Expanded(child: Text(name, maxLines: 1, overflow: TextOverflow.ellipsis)),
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
    return Padding(
      padding: const EdgeInsets.only(bottom: 4),
      child: Text(lan._hostLine,
          style: TextStyle(fontSize: 12, color: ZhidieColors.subText(context))),
    );
  }
}

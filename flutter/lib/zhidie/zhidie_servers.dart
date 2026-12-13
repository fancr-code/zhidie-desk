import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:url_launcher/url_launcher.dart';

import '../common.dart' show showToast;
import '../models/platform_model.dart';
import 'zhidie_addon_intro.dart';
import 'zhidie_dialog_style.dart';
import 'zhidie_glass.dart';
import 'zhidie_lan.dart';
import 'zhidie_ssh.dart';
import 'zhidie_theme.dart';

/// 工具 → 服务器直连：每台云电脑经 SSH 连到的服务器。随虚拟局域网开通。
class ZhidieServersPanel extends StatefulWidget {
  final List<(String id, String name, bool? online)> devices;
  const ZhidieServersPanel({Key? key, required this.devices}) : super(key: key);

  @override
  State<ZhidieServersPanel> createState() => _ZhidieServersPanelState();
}

class _ZhidieServersPanelState extends State<ZhidieServersPanel> {
  final _ssh = <String, GlobalKey<ZhidieSshServersState>>{};

  Future<void> _fillAddress(String ip) async {
    final devices = widget.devices;
    if (devices.isEmpty) return;
    if (!ZhidieLanStatus.read().enabled) {
      showToast('请先打开本机的虚拟局域网');
      return;
    }
    final id = devices.length == 1
        ? devices.first.$1
        : await showDialog<String>(
            context: context,
            builder: (context) => SimpleDialog(
              title: const Text('将地址填入哪台云电脑的 SSH 表单？'),
              children: [
                for (final (id, name, _) in devices)
                  SimpleDialogOption(
                    onPressed: () => Navigator.of(context).pop(id),
                    child: Text(name),
                  ),
              ],
            ),
          );
    if (!mounted || id == null) return;
    final device = widget.devices.where((device) => device.$1 == id).firstOrNull;
    if (device?.$3 != true) {
      showToast(device?.$3 == false ? '这台云电脑已离线' : '还无法确认这台云电脑在线');
      return;
    }
    _ssh[id]?.currentState?.fillAddress(ip);
  }

  @override
  Widget build(BuildContext context) => ListenableBuilder(
      listenable: zhidieLanSwitchChanges,
      builder: (context, _) => _buildPanel(context));

  Widget _buildPanel(BuildContext context) {
    final devices = widget.devices;
    final ids = {for (final device in devices) device.$1};
    _ssh.removeWhere((id, _) => !ids.contains(id));
    final text = ZhidieColors.text(context);
    final sub = ZhidieColors.subText(context);
    final accent = ZhidieColors.accent(context);
    final lanOn = ZhidieLanStatus.read().enabled;
    final addons = ZhidieAddons.state.value;
    return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      Text('服务器直连', style: TextStyle(fontSize: 20,
          fontWeight: FontWeight.w700, color: text)),
      const SizedBox(height: 6),
      Text('让云电脑经 SSH 连上你的服务器，在云电脑里打开终端就能操作。',
          style: TextStyle(fontSize: 12.5, height: 1.6, color: sub)),
      Padding(
        padding: const EdgeInsets.only(top: 4),
        child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Icon(Icons.bolt_rounded, size: 15, color: accent),
          const SizedBox(width: 4),
          Expanded(child: Text('没有服务器？知迭提供计算服务器，联系客服开通后在这里添加即可。',
              style: TextStyle(fontSize: 12.5, height: 1.5, color: accent))),
        ]),
      ),
      if (addons.known && addons.allows(ZhidieAddon.servers)) ...[
        const SizedBox(height: 14),
        ZhidieLanServers(
          load: () => bind.mainZhidieLanServers(),
          generate: () => bind.mainZhidieLanServerCode(),
          remove: (id) => bind.mainZhidieLanServerRemove(id: id),
          onFillAddress: devices.isEmpty ? null : _fillAddress,
        ),
      ],
      if (!lanOn)
        Padding(
          padding: const EdgeInsets.only(top: 10),
          child: Row(children: [
            const Icon(Icons.info_outline, size: 16, color: ZhidieColors.orange),
            const SizedBox(width: 6),
            const Expanded(child: Text('添加和测试服务器前，请先打开本机的虚拟局域网。',
                style: TextStyle(fontSize: 12.5, color: ZhidieColors.orange))),
            TextButton(
              onPressed: () => showDialog<void>(context: context,
                  builder: (_) => const ZhidieLanDialog()),
              child: const Text('打开虚拟局域网'),
            ),
          ]),
        ),
      const SizedBox(height: 14),
      if (devices.isEmpty)
        Text('还没有可用的云电脑。', style: TextStyle(fontSize: 13, color: sub)),
      for (final (id, name, online) in devices) ...[
        ZhidieFrost(radius: 16, child: Padding(
          padding: const EdgeInsets.fromLTRB(16, 12, 12, 8),
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Row(children: [
              Text(name, style: TextStyle(fontSize: 15,
                  fontWeight: FontWeight.w700, color: text)),
              const SizedBox(width: 8),
              Text(online == true ? '在线' : online == false ? '离线' : '',
                  style: TextStyle(fontSize: 12,
                      color: online == true ? ZhidieColors.online : sub)),
            ]),
            ZhidieSshServers(key: _ssh.putIfAbsent(id, GlobalKey.new), deviceId: id,
                enabled: online == true && lanOn, initiallyOpen: devices.length == 1),
          ]),
        )),
        const SizedBox(height: 12),
      ],
    ]);
  }
}

class ZhidieLanServers extends StatefulWidget {
  final Future<String> Function() load, generate;
  final Future<String> Function(String) remove;
  final ValueChanged<String>? onFillAddress;

  const ZhidieLanServers({
    super.key,
    required this.load,
    required this.generate,
    required this.remove,
    this.onFillAddress,
  });

  @override
  State<ZhidieLanServers> createState() => _ZhidieLanServersState();
}

class _ZhidieLanServersState extends State<ZhidieLanServers> {
  List<_LanServer> _servers = const [];
  Map<String, dynamic> _downloads = const {};
  String _installUrl = '', _command = '', _error = '';
  ({String label, DateTime deadline})? _validity;
  Timer? _expiry;
  bool _busy = false;

  @override
  void initState() {
    super.initState();
    _run(_load);
  }

  @override
  void dispose() {
    _expiry?.cancel();
    super.dispose();
  }

  Future<Map<String, dynamic>> _reply(Future<String> request) async {
    final value = jsonDecode(await request) as Map<String, dynamic>;
    final error = value['error'];
    if (error is String) throw _LanError(error);
    return value;
  }

  Future<void> _run(Future<void> Function() action) async {
    if (_busy) return;
    setState(() {
      _error = '';
      _busy = true;
    });
    try {
      await action();
    } on _LanError catch (e) {
      if (mounted) setState(() => _error = e.message);
    } catch (_) {
      if (mounted) setState(() => _error = '知迭局域网操作失败，请重试');
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Future<void> _load() async {
    final data = await _reply(widget.load());
    final servers = [
      for (final item in data['servers'] as List)
        _LanServer.fromJson(item as Map<String, dynamic>),
    ];
    final downloads = data['downloads'] as Map<String, dynamic>;
    final installUrl = data['install_url'] as String;
    if (!mounted) return;
    setState(() {
      _servers = servers;
      _downloads = downloads;
      _installUrl = installUrl;
      if (installUrl.isEmpty) _clearCommand();
    });
  }

  void _clearCommand() {
    _expiry?.cancel();
    _command = '';
    _validity = null;
  }

  void _expireCommand() {
    if (mounted) setState(() => _command = '');
  }

  Future<void> _generate() async {
    final data = await _reply(widget.generate());
    if (!mounted) return;
    _clearCommand();
    final command = data['command'] as String;
    final seconds = data['expires_in'];
    if (seconds is! int || seconds <= 0) {
      throw const _LanError('无法确认接入命令有效期，请重新生成');
    }
    final ttl = Duration(seconds: seconds);
    final label = seconds % 3600 == 0 ? '${seconds ~/ 3600} 小时'
        : seconds % 60 == 0 ? '${seconds ~/ 60} 分钟' : '$seconds 秒';
    _validity = (label: label, deadline: DateTime.now().add(ttl));
    _command = command;
    _expiry = Timer(ttl, _expireCommand);
  }

  Future<void> _copyCommand() async {
    final validity = _validity;
    if (validity == null || _command.isEmpty) return;
    if (!DateTime.now().isBefore(validity.deadline)) {
      _expireCommand();
      return;
    }
    await Clipboard.setData(ClipboardData(text: _command));
    if (mounted) showToast('已复制接入命令');
  }

  Future<void> _remove(String id, String name) async {
    final confirmed = await showDialog<bool>(
      context: context,
      barrierColor: zhidieDialogBarrierColor(Colors.black54),
      builder: (context) => zhidieDialogBlur(AlertDialog(
        title: Text('将「$name」移出局域网？'),
        content: const Text('移出后，这台服务器会立即断开。再次接入需要生成新的接入命令。'),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(context).pop(false),
            child: const Text('取消'),
          ),
          TextButton(
            onPressed: () => Navigator.of(context).pop(true),
            style: TextButton.styleFrom(foregroundColor: ZhidieColors.danger),
            child: const Text('确认移出'),
          ),
        ],
      )),
    );
    if (!mounted || confirmed != true) return;
    await _run(() async {
      final data = await _reply(widget.remove(id));
      if (data['ok'] != true) throw const _LanError('移出局域网失败，请重试');
      if (mounted) {
        setState(() => _servers = _servers.where((s) => s.id != id).toList());
        await _load();
      }
    });
  }

  Uri? _downloadUri(String arch) {
    final entry = _downloads[arch];
    final url = entry is Map ? entry['url'] : null;
    final uri = url is String ? Uri.tryParse(url) : null;
    return uri != null && uri.scheme == 'https' && uri.host.isNotEmpty
        ? uri
        : null;
  }

  @override
  Widget build(BuildContext context) => ZhidieFrost(
        radius: 16,
        child: Padding(
          padding: const EdgeInsets.all(16),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text('服务器在内网、没有公网地址？',
                  style: Theme.of(context).textTheme.titleMedium),
              const Text('把 Linux 服务器接入知迭局域网，你的电脑和云电脑就能访问它；'
                  '它不能反过来访问你的电脑和云电脑，其他客户也看不到它。'),
              Wrap(
                spacing: 8,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: [
                  const Text('1.'),
                  OutlinedButton(
                    onPressed: _busy || _installUrl.isEmpty
                        ? null
                        : () => _run(_generate),
                    child: const Text('生成接入命令'),
                  ),
                  if (_validity != null) ...[
                    Text(_command.isEmpty ? '接入命令已过期，请重新生成'
                        : '一次性命令，${_validity!.label}内有效'),
                    TextButton(
                      onPressed: _busy || _command.isEmpty ? null : () => _run(_copyCommand),
                      child: const Text('复制命令'),
                    ),
                  ],
                ],
              ),
              const Text('2. 在服务器上运行接入命令'),
              Text('服务器上已装其他虚拟局域网软件的，请先联系客服。',
                  style: TextStyle(fontSize: 12, color: ZhidieColors.subText(context))),
              if (_command.isNotEmpty) SelectableText(_command),
              Wrap(
                spacing: 8,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: [
                  const Text('手动下载 Linux 版（可选）'),
                  // 「amd64」 next to 「arm64」 reads as the same word twice: name the chips by
                  // the processor people know their server has.
                  for (final (arch, label) in const [
                    ('amd64', 'Intel / AMD（x86_64）'),
                    ('arm64', 'ARM（aarch64）'),
                  ])
                    TextButton(
                      onPressed: _busy ? null : switch (_downloadUri(arch)) {
                        final Uri uri => () => _run(() async {
                            if (!await launchUrl(uri, mode: LaunchMode.externalApplication)) {
                              throw const _LanError('无法打开下载链接');
                            }
                          }),
                        null => null,
                      },
                      child: Text(label),
                    ),
                  if (!_busy && _error.isEmpty && _downloads.isEmpty)
                    const Text('安装包暂未发布'),
                ],
              ),
              Wrap(
                spacing: 8,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: [
                  const Text('3. 已接入的服务器'),
                  TextButton(
                    onPressed: _busy ? null : () => _run(_load),
                    child: const Text('刷新列表'),
                  ),
                ],
              ),
              if (_busy) const LinearProgressIndicator(),
              if (!_busy && _servers.isEmpty && _error.isEmpty)
                const Text('还没有服务器接入知迭局域网'),
              for (final server in _servers)
                _buildServer(server),
              if (_error.isNotEmpty)
                Text(_error, style: const TextStyle(color: ZhidieColors.danger)),
            ],
          ),
        ),
      );

  Widget _buildServer(_LanServer server) {
    return Wrap(
      spacing: 12,
      crossAxisAlignment: WrapCrossAlignment.center,
      children: [
        Text(server.name),
        Text(server.ip.isEmpty ? '暂无局域网地址' : server.ip),
        Text(server.status),
        TextButton(
          onPressed: server.ip.isEmpty || widget.onFillAddress == null
              ? null
              : () => widget.onFillAddress?.call(server.ip),
          child: const Text('填入地址'),
        ),
        TextButton(
          onPressed: _busy ? null : () => _remove(server.id, server.name),
          style: TextButton.styleFrom(foregroundColor: ZhidieColors.danger),
          child: const Text('移出局域网'),
        ),
      ],
    );
  }
}

class _LanServer {
  final String id, name, ip;
  final bool suspended, online;
  final int? deleteAt;

  _LanServer.fromJson(Map<String, dynamic> json)
      : id = json['id'] as String,
        name = json['name'] as String,
        ip = json['ip'] as String,
        suspended = json['state'] == 'suspended',
        online = json['online'] == true,
        deleteAt = (json['delete_at'] as num?)?.toInt();

  String get status {
    if (!suspended) return online ? '在线' : '离线';
    final seconds = deleteAt;
    if (seconds == null) return '已暂停';
    final date = DateTime.fromMillisecondsSinceEpoch(seconds * 1000);
    return '已暂停（${date.year} 年 ${date.month} 月 ${date.day} 日删除）';
  }
}

class _LanError implements Exception {
  final String message;
  const _LanError(this.message);
}

import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../common.dart' show showToast;
import '../models/platform_model.dart';
import 'zhidie_dialog_style.dart';
import 'zhidie_theme.dart';

const _mono = TextStyle(fontFamily: 'Consolas', fontSize: 12, height: 1.45);
const _busyStates = {'adding', 'testing', 'removing'};

class ZhidieSshServer {
  final String alias, name, host, user, pubkey, status, message, fingerprint;
  final String shortcut;
  final int port;

  ZhidieSshServer.fromJson(Map<String, dynamic> json)
      : alias = '${json['alias'] ?? ''}',
        name = '${json['name'] ?? ''}',
        host = '${json['host'] ?? ''}',
        user = '${json['user'] ?? ''}',
        pubkey = json['pubkey'] is String ? json['pubkey'] : '',
        status = '${json['status'] ?? ''}',
        message = json['message'] is String ? json['message'] : '',
        fingerprint = json['fingerprint'] is String ? json['fingerprint'] : '',
        shortcut = json['shortcut'] is String ? json['shortcut'] : '',
        port = json['port'] is num ? (json['port'] as num).toInt() : 22;

  bool get busy => _busyStates.contains(status);
  String get address => '$user@$host${port == 22 ? '' : ':$port'}';
  String get installCommand =>
      "mkdir -p ~/.ssh && echo '$pubkey' >> ~/.ssh/authorized_keys";
}

(String, Color) _statusLabel(BuildContext context, String status) => switch (status) {
      'adding' => ('正在添加…', ZhidieColors.detailSubtitle(context)),
      'untested' => ('未测试', ZhidieColors.detailSubtitle(context)),
      'testing' => ('正在测试…', ZhidieColors.detailSubtitle(context)),
      'connected' => ('已连通', ZhidieColors.isDark(context)
          ? ZhidieColors.darkSuccess : ZhidieColors.onlineText),
      'auth_refused' => ('认证被拒', ZhidieColors.warning(context)),
      'unreachable' => ('连不上', ZhidieColors.warning(context)),
      'timeout' => ('连接超时', ZhidieColors.warning(context)),
      'host_key_changed' => ('主机指纹已变化', ZhidieColors.destructive(context)),
      'removing' => ('正在删除…', ZhidieColors.detailSubtitle(context)),
      _ => ('失败', ZhidieColors.destructive(context)),
    };

/// SSH servers reachable from one cloud PC. Keys are
/// made on the cloud PC; only the public key comes back here.
class ZhidieSshServers extends StatefulWidget {
  final String deviceId;
  final bool enabled;
  final bool initiallyOpen;
  const ZhidieSshServers({Key? key, required this.deviceId, required this.enabled,
      this.initiallyOpen = false})
      : super(key: key);

  @override
  State<ZhidieSshServers> createState() => ZhidieSshServersState();
}

class ZhidieSshServersState extends State<ZhidieSshServers> {
  final _host = TextEditingController();
  List<ZhidieSshServer> _servers = const [];
  bool _open = false;
  String _error = '';
  Timer? _poll;

  @override
  void initState() {
    super.initState();
    _open = widget.initiallyOpen;
    _read();
  }

  @override
  void dispose() {
    _poll?.cancel();
    _host.dispose();
    super.dispose();
  }

  void fillAddress(String ip) {
    _host.text = ip;
    setState(() => _open = true);
  }

  void _read() {
    var servers = const <ZhidieSshServer>[];
    try {
      final json = jsonDecode(bind.mainZhidieSshList(id: widget.deviceId));
      if (json is List) {
        servers = [
          for (final item in json)
            if (item is Map<String, dynamic>) ZhidieSshServer.fromJson(item),
        ];
      }
    } catch (_) {}
    if (servers.any((s) => s.busy)) {
      _poll ??= Timer.periodic(const Duration(seconds: 2), (_) => _read());
    } else {
      _poll?.cancel();
      _poll = null;
    }
    if (mounted) setState(() => _servers = servers);
  }

  void _run(String error) {
    setState(() => _error = error);
    _read();
  }

  String _add(Map<String, Object> target) {
    final error = bind.mainZhidieSshAdd(id: widget.deviceId, target: jsonEncode(target));
    _run(error);
    return error;
  }

  Future<void> _remove(ZhidieSshServer server) async {
    final deviceId = widget.deviceId;
    final ok = await showDialog<bool>(
      context: context,
      barrierColor: zhidieDialogBarrierColor(Colors.black54, context),
      builder: (context) => zhidieDialogBlur(AlertDialog(
        title: Text('删除服务器「${server.name}」'),
        content: Text('会删除云电脑（ID $deviceId）上为它生成的密钥、SSH 配置和桌面快捷方式。'
            '服务器上已添加的公钥需要你自己移除。'),
        actions: [
          OutlinedButton(onPressed: () => Navigator.of(context).pop(false),
              child: const Text('取消')),
          OutlinedButton(onPressed: () => Navigator.of(context).pop(true),
              style: OutlinedButton.styleFrom(foregroundColor: ZhidieColors.destructive(context)),
              child: const Text('删除')),
        ],
      )),
    );
    if (ok == true && mounted && widget.deviceId == deviceId) {
      _run(bind.mainZhidieSshRemove(id: deviceId, alias: server.alias));
    }
  }

  Future<void> _copy(String text, String toast) async {
    await Clipboard.setData(ClipboardData(text: text));
    showToast(toast);
  }

  @override
  Widget build(BuildContext context) => ZhidieSshServersView(
        servers: _servers,
        open: _open,
        enabled: widget.enabled,
        error: _error,
        host: _host,
        onToggle: () {
          if (_open) _host.clear();
          setState(() => _open = !_open);
        },
        onAdd: _add,
        onTest: (s) => _run(bind.mainZhidieSshTest(id: widget.deviceId, alias: s.alias)),
        onRemove: _remove,
        onCopy: _copy,
      );
}

class ZhidieSshServersView extends StatelessWidget {
  final List<ZhidieSshServer> servers;
  final bool open, enabled;
  final String error;
  final TextEditingController host;
  final VoidCallback onToggle;
  final String Function(Map<String, Object> target) onAdd;
  final ValueChanged<ZhidieSshServer> onTest, onRemove;
  final void Function(String text, String toast) onCopy;

  const ZhidieSshServersView({Key? key, required this.servers,
      required this.open, required this.enabled, required this.error, required this.host,
      required this.onToggle, required this.onAdd, required this.onTest,
      required this.onRemove, required this.onCopy}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    final sub = ZhidieColors.subText(context);
    final connected = servers.where((s) => s.status == 'connected').length;
    return Padding(
      padding: const EdgeInsets.only(top: 8),
      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        InkWell(
          borderRadius: BorderRadius.circular(8),
          onTap: onToggle,
          child: Padding(
            padding: const EdgeInsets.symmetric(vertical: 4),
            child: Row(mainAxisSize: MainAxisSize.min, children: [
              Icon(Icons.dns_outlined, size: 16, color: ZhidieColors.accent(context)),
              const SizedBox(width: 6),
              Text('其他服务器（SSH）', style: TextStyle(fontSize: 13,
                  fontWeight: FontWeight.w600, color: ZhidieColors.text(context))),
              const SizedBox(width: 8),
              Text(servers.isEmpty ? '未添加' : '${servers.length} 台 · 已连通 $connected',
                  style: TextStyle(fontSize: 12, color: sub)),
              Icon(open ? Icons.expand_less_rounded : Icons.expand_more_rounded,
                  size: 18, color: sub),
            ]),
          ),
        ),
        if (open) ...[
          Padding(
            padding: const EdgeInsets.only(top: 2, bottom: 8),
            child: Text('云电脑经 SSH 连上这些服务器，服务器需要能从云电脑访问，只支持密钥登录。'
                '连通后，可在云电脑的终端里运行 SSH 命令。',
                style: TextStyle(fontSize: 12, height: 1.5, color: sub)),
          ),
          Padding(
            padding: const EdgeInsets.only(bottom: 8),
            child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
              Icon(Icons.bolt_rounded, size: 15, color: ZhidieColors.accent(context)),
              const SizedBox(width: 4),
              Expanded(child: Text('没有服务器？知迭提供计算服务器，云电脑上的智能体经 SSH 辅助你在上面算：写脚本、跑任务、盯进度。'
                  '联系客服开通后在此添加即可。',
                  style: TextStyle(fontSize: 12, height: 1.5, color: ZhidieColors.accent(context)))),
            ]),
          ),
          for (final server in servers)
            _ServerTile(server: server, enabled: enabled,
                onTest: onTest, onRemove: onRemove, onCopy: onCopy),
          if (error.isNotEmpty)
            Padding(padding: const EdgeInsets.only(bottom: 6),
              child: SelectableText(error, style: TextStyle(
                  fontSize: 12, color: ZhidieColors.destructive(context)))),
          ZhidieSshAddForm(enabled: enabled, onAdd: onAdd, host: host),
        ],
      ]),
    );
  }
}

class _ServerTile extends StatelessWidget {
  final ZhidieSshServer server;
  final bool enabled;
  final ValueChanged<ZhidieSshServer> onTest, onRemove;
  final void Function(String text, String toast) onCopy;
  const _ServerTile({required this.server, required this.enabled,
      required this.onTest, required this.onRemove, required this.onCopy});

  @override
  Widget build(BuildContext context) {
    final sub = ZhidieColors.subText(context);
    final dark = ZhidieColors.isDark(context);
    final (label, color) = _statusLabel(context, server.status);
    final changed = server.status == 'host_key_changed';
    final showKey = server.pubkey.isNotEmpty &&
        !const {'connected', 'host_key_changed', 'removing'}.contains(server.status);
    final canAct = enabled && !server.busy;
    final shortcutName = server.shortcut.replaceFirst(RegExp(r'\.lnk$', caseSensitive: false), '');
    Widget box(String text, String copyLabel, String toast) => Container(
          margin: const EdgeInsets.only(top: 6),
          padding: const EdgeInsets.only(left: 10),
          decoration: BoxDecoration(
              color: dark ? ZhidieColors.darkInput : ZhidieColors.text(context).withOpacity(.05),
              borderRadius: BorderRadius.circular(8)),
          child: Row(children: [
            Expanded(child: Text(text, maxLines: 2, overflow: TextOverflow.ellipsis,
                style: _mono.copyWith(color: ZhidieColors.text(context)))),
            TextButton.icon(onPressed: () => onCopy(text, toast),
                icon: const Icon(Icons.copy_rounded, size: 14),
                label: Text(copyLabel)),
          ]),
        );
    return Container(
      margin: const EdgeInsets.only(bottom: 8),
      padding: const EdgeInsets.fromLTRB(12, 10, 8, 10),
      decoration: BoxDecoration(
        color: dark ? ZhidieColors.darkSurface : Colors.white.withOpacity(0.55),
        borderRadius: BorderRadius.circular(12),
        border: Border.all(color: changed
            ? ZhidieColors.destructive(context).withOpacity(.6)
            : dark ? ZhidieColors.darkBorder : Colors.white.withOpacity(0.95)),
      ),
      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Row(children: [
          Expanded(child: Row(children: [
            Text(server.name, style: TextStyle(fontSize: 13.5,
                fontWeight: FontWeight.w600, color: ZhidieColors.text(context))),
            const SizedBox(width: 8),
            Flexible(child: Text(server.address, maxLines: 1,
                overflow: TextOverflow.ellipsis, style: _mono.copyWith(color: sub))),
            const SizedBox(width: 10),
            Text(label, style: TextStyle(fontSize: 12, color: color,
                fontWeight: changed ? FontWeight.w600 : FontWeight.w400)),
          ])),
          TextButton(onPressed: canAct ? () => onTest(server) : null,
              child: const Text('测试连接')),
          TextButton(onPressed: canAct ? () => onRemove(server) : null,
              style: TextButton.styleFrom(foregroundColor: ZhidieColors.destructive(context)),
              child: const Text('删除')),
        ]),
        if (server.message.isNotEmpty)
          Padding(padding: const EdgeInsets.only(top: 2),
            child: SelectableText(server.message, style: TextStyle(fontSize: 12,
                color: changed ? ZhidieColors.destructive(context) : sub))),
        if (server.fingerprint.isNotEmpty && server.status == 'connected')
          Padding(padding: const EdgeInsets.only(top: 2),
            child: SelectableText.rich(TextSpan(children: [
              const TextSpan(text: '主机指纹  '),
              TextSpan(text: server.fingerprint, style: _mono.copyWith(fontSize: 11.5)),
            ]), style: TextStyle(fontSize: 12, color: sub))),
        if (server.status == 'connected' && server.alias.isNotEmpty) ...[
          const SizedBox(height: 6),
          Text(shortcutName.isEmpty
              ? '在云电脑里打开终端（PowerShell），运行这一行就连上了：'
              : '云电脑桌面上已放好「$shortcutName」，远程进云电脑后双击它就能连上。'
                '也可以在终端里运行下面这一行。删除这台服务器时，桌面上的快捷方式会一起删除。',
              style: TextStyle(fontSize: 12, color: sub)),
          box('ssh zd-${server.alias}', '复制命令', '已复制，到云电脑的终端里粘贴回车'),
        ],
        if (showKey) ...[
          const SizedBox(height: 6),
          Text('在服务器上运行这一行，把云电脑的公钥加进去，然后点「测试连接」：',
              style: TextStyle(fontSize: 12, color: sub)),
          box(server.installCommand, '复制命令', '已复制添加命令'),
          box(server.pubkey, '复制公钥', '已复制公钥'),
        ],
      ]),
    );
  }
}

class ZhidieSshAddForm extends StatefulWidget {
  final bool enabled;
  final TextEditingController host;
  final String Function(Map<String, Object> target) onAdd;
  const ZhidieSshAddForm({Key? key, required this.enabled, required this.onAdd,
      required this.host})
      : super(key: key);

  @override
  State<ZhidieSshAddForm> createState() => _AddFormState();
}

class _AddFormState extends State<ZhidieSshAddForm> {
  final _name = TextEditingController();
  TextEditingController get _host => widget.host;
  final _port = TextEditingController(text: '22');
  final _user = TextEditingController();

  @override
  void dispose() {
    for (final c in [_name, _port, _user]) {
      c.dispose();
    }
    super.dispose();
  }

  void _submit() {
    final error = widget.onAdd({
      'name': _name.text.trim(),
      'host': _host.text.trim(),
      'port': int.tryParse(_port.text.trim()) ?? 22,
      'user': _user.text.trim(),
    });
    if (error.isEmpty) {
      _name.clear();
      _host.clear();
      _user.clear();
      _port.text = '22';
    }
  }

  @override
  Widget build(BuildContext context) {
    Widget field(TextEditingController c, String label, {int flex = 3,
            List<TextInputFormatter>? formatters}) =>
        Expanded(flex: flex, child: Padding(
          padding: const EdgeInsets.only(right: 8),
          child: TextField(controller: c, enabled: widget.enabled,
              inputFormatters: formatters,
              onSubmitted: (_) => _submit(),
              style: const TextStyle(fontSize: 13),
              decoration: InputDecoration(hintText: label)),
        ));
    return AnimatedBuilder(
      animation: Listenable.merge([_name, _host, _user]),
      builder: (context, _) {
        final ready = widget.enabled && _name.text.trim().isNotEmpty &&
            _host.text.trim().isNotEmpty && _user.text.trim().isNotEmpty;
        return Row(children: [
          field(_name, '名称'),
          field(_host, '地址（域名或 IP）', flex: 4),
          field(_port, '端口', flex: 1,
              formatters: [FilteringTextInputFormatter.digitsOnly]),
          field(_user, '用户名', flex: 2),
          FilledButton(onPressed: ready ? _submit : null, child: const Text('添加')),
        ]);
      },
    );
  }
}

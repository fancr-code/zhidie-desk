import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:get/get.dart';
import 'package:http/http.dart' as http;
import 'package:url_launcher/url_launcher.dart';

import '../common.dart';
import '../common/formatter/id_formatter.dart';
import '../consts.dart';
import '../desktop/pages/desktop_home_page.dart' show setPasswordDialog;
import '../models/peer_model.dart';
import '../models/platform_model.dart';
import '../models/server_model.dart';
import '../models/state_model.dart';
import 'zhidie_assistance_credentials.dart';
import 'zhidie_glass.dart';
import 'zhidie_install.dart';
import 'zhidie_platform.dart';
import 'zhidie_theme.dart';

/// Reads only local peer history and the upstream remote-control service state.
class ZhidieAssistancePage extends StatefulWidget {
  final bool recentOnly;
  const ZhidieAssistancePage({Key? key, this.recentOnly = false}) : super(key: key);

  @override
  State<ZhidieAssistancePage> createState() => _ZhidieAssistancePageState();
}

class _ZhidieAssistancePageState extends State<ZhidieAssistancePage> {
  final _id = IDTextEditingController();
  bool _reveal = false;
  bool? _permanentSet;
  final _known = <String>{};
  final _managed = <String>{};
  bool _checkingPeers = false;

  @override
  void initState() {
    super.initState();
    gFFI.recentPeersModel.addListener(_classifyRecent);
    bind.mainLoadRecentPeers();
    _readPermanentPassword();
    unawaited(_classifyRecent());
  }

  Future<void> _readPermanentPassword() async {
    final set = await bind.mainGetCommon(key: 'permanent-password-set') == 'true';
    if (mounted) setState(() => _permanentSet = set);
  }

  @override
  void didUpdateWidget(ZhidieAssistancePage oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.recentOnly != widget.recentOnly) {
      _reveal = false;
      bind.mainLoadRecentPeers();
      _readPermanentPassword();
    }
  }

  @override
  void dispose() {
    gFFI.recentPeersModel.removeListener(_classifyRecent);
    _id.dispose();
    super.dispose();
  }

  Future<Set<String>> _managedIds(List<String> ids) async {
    final result = <String>{};
    final remote = <String>[];
    for (final id in ids) {
      if (await bind.mainGetPeerOption(id: id, key: 'zhidie-managed-peer') == 'Y') {
        result.add(id);
      } else if (RegExp(r'^(?:[0-9]{1,10}|[A-Za-z][A-Za-z0-9_-]{5,15})$').hasMatch(id)) {
        remote.add(id);
      }
    }
    if (remote.isEmpty || !gFFI.userModel.isLogin) return result;
    try {
      final api = await bind.mainGetApiServer();
      for (var offset = 0; offset < remote.length; offset += 100) {
        final response = await http.post(Uri.parse('$api/zhidie/connect/known'),
          headers: {...getHttpHeaders(), 'Content-Type': 'application/json'},
          body: jsonEncode({'ids': remote.skip(offset).take(100).toList()}),
        ).timeout(const Duration(seconds: 8));
        if (response.statusCode != 200) break;
        final body = jsonDecode(utf8.decode(response.bodyBytes)) as Map<String, dynamic>;
        final managed = (body['ids'] as List).whereType<String>().toSet();
        for (final id in remote.skip(offset).take(100).where(managed.contains)) {
          await bind.mainForgetPassword(id: id);
          await bind.mainSetPeerOption(id: id, key: 'zhidie-managed-peer', value: 'Y');
          result.add(id);
        }
      }
    } catch (_) {
      // The Host enforces the same rule when the platform lookup is unavailable.
    }
    return result;
  }

  Future<void> _classifyRecent() async {
    if (_checkingPeers) return;
    final ids = gFFI.recentPeersModel.peers.map((peer) => peer.id)
        .where((id) => !_known.contains(id)).toSet().toList();
    if (ids.isEmpty) return;
    _checkingPeers = true;
    final managed = await _managedIds(ids);
    _checkingPeers = false;
    if (!mounted) return;
    setState(() {
      _known.addAll(ids);
      _managed.addAll(managed);
    });
    unawaited(_classifyRecent());
  }

  Iterable<Peer> get _remotePeers => gFFI.recentPeersModel.peers
      .where((peer) => _known.contains(peer.id) && !_managed.contains(peer.id));

  Future<void> _connect() async {
    final id = _id.id;
    if (id.isEmpty) return;
    final managed = await _managedIds([id]);
    if (!mounted || id != _id.id) return;
    if (managed.isNotEmpty) {
      showToast('这是知迭云电脑，请登录知迭后从「云电脑」连接');
      return;
    }
    connect(context, id);
  }

  String _peerName(Peer peer) =>
      peer.alias.trim().isNotEmpty ? peer.alias.trim() : formatID(peer.id);

  bool _hasTemporaryPassword(ServerModel model) =>
      zhidieHasTemporaryPassword(model.verificationMethod, model.approveMode);

  bool _canShare(ServerModel model) =>
      !mainGetBoolOptionSync(kOptionStopService) &&
      stateGlobal.svcStatus.value == SvcStatus.ready &&
      trimID(model.serverId.text).isNotEmpty &&
      model.serverId.text != translate('Generating ...') &&
      (!_hasTemporaryPassword(model) ||
          (model.serverPasswd.text.isNotEmpty &&
              model.serverPasswd.text != '-' &&
              model.serverPasswd.text != translate('Generating ...')));

  Future<void> _share(ServerModel model) async {
    if (!_canShare(model)) return;
    await Clipboard.setData(ClipboardData(
        text: zhidieAssistanceShareText(
          id: trimID(model.serverId.text),
          temporaryPassword: model.serverPasswd.text,
          verificationMethod: model.verificationMethod,
          approveMode: model.approveMode,
        )));
    showToast('已复制');
  }

  Widget _card(Widget child) => ZhidieFrost(radius: 16,
      child: Padding(padding: EdgeInsets.all(macStyle(context) == null ? 20 : 16), child: child));

  @override
  Widget build(BuildContext context) => SingleChildScrollView(
    padding: macStyle(context) == null
        ? const EdgeInsets.symmetric(horizontal: 26, vertical: 22)
        : ZhidieMacStyle.pageInsets,
    child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      Text(widget.recentOnly ? '最近连接' : '远程协助',
          style: Theme.of(context).textTheme.headlineSmall),
      const SizedBox(height: 16),
      if (widget.recentOnly)
        _recentList(context)
      else ...[
        if (!bind.mainIsInstalled() && !bind.isDisableInstallation()) ...[
          const ZhidieInstallBanner(),
          const SizedBox(height: 14),
        ],
        AnimatedBuilder(
          animation: Listenable.merge([gFFI.serverModel,
              gFFI.serverModel.serverId, gFFI.serverModel.serverPasswd]),
          builder: (context, _) => Obx(() => _localCard(context)),
        ),
        const SizedBox(height: 16),
        _connectionCard(context),
        const SizedBox(height: 16),
        _footer(context, Icons.info_outline,
            '连接其他设备时仅支持点对点直连，部分网络环境可能无法连接；连接知迭云电脑时提供加速线路'),
      ],
    ]),
  );

  void _macPermissions() {
    Widget permission(String label, String pane, bool Function({required bool prompt}) check) {
      final granted = check(prompt: false);
      return ListTile(
        title: Text(label),
        trailing: Text(granted ? '已允许' : '前往设置'),
        onTap: granted ? null : () async {
          check(prompt: true);
          if (!await launchUrl(Uri.parse(
              'x-apple.systempreferences:com.apple.preference.security?Privacy_$pane'))) {
            showToast('请在系统设置的「隐私与安全性」中允许$label');
          }
        },
      );
    }
    showDialog<void>(context: context, builder: (context) => AlertDialog(
      title: const Text('允许他人协助这台 Mac'),
      content: SizedBox(width: 360, child: Column(mainAxisSize: MainAxisSize.min, children: [
        const Text('仅连接云电脑时无需授权。接受远程协助前，请允许以下权限。'),
        if (bind.mainIsInstalled() && !bind.mainIsInstalledDaemon(prompt: false))
          ListTile(title: const Text('后台服务'), trailing: const Text('安装'),
              onTap: () => bind.mainIsInstalledDaemon(prompt: true)),
        permission('屏幕录制', 'ScreenCapture', bind.mainIsCanScreenRecording),
        permission('辅助功能', 'Accessibility', bind.mainIsProcessTrusted),
        permission('输入监控', 'ListenEvent', bind.mainIsCanInputMonitoring),
      ])),
      actions: [TextButton(onPressed: () => Navigator.pop(context), child: const Text('关闭'))],
    ));
  }

  Widget _localCard(BuildContext context) {
    final model = gFFI.serverModel;
    final stopped = Get.find<RxBool>(tag: 'stop-service').value;
    final ready = !stopped && stateGlobal.svcStatus.value == SvcStatus.ready;
    final color = ready ? ZhidieColors.positiveText(context) : ZhidieColors.warningText(context);
    final showPassword = _hasTemporaryPassword(model) && !stopped;
    return _card(Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      Row(children: [
        Text('本机', style: Theme.of(context).textTheme.titleMedium),
        const SizedBox(width: 12),
        Container(
          padding: const EdgeInsets.symmetric(horizontal: 9, vertical: 4),
          decoration: BoxDecoration(color: color.withOpacity(.10),
              borderRadius: BorderRadius.circular(20)),
          child: Text(ready ? '● 可被连接' : '服务未运行',
              style: TextStyle(fontSize: 12, fontWeight: FontWeight.w500, color: color)),
        ),
        if (stopped)
          TextButton(onPressed: () => start_service(true), child: const Text('启动服务')),
        const Spacer(),
        if (zhidieMacClient)
          TextButton(onPressed: _macPermissions, child: const Text('被协助权限')),
        TextButton(onPressed: _canShare(model) ? () => _share(model) : null,
            style: TextButton.styleFrom(foregroundColor: ZhidieColors.accentText(context)),
            child: const Text('复制并分享')),
      ]),
      const SizedBox(height: 16),
      Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Expanded(child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          _label(context, '设备码'),
          const SizedBox(height: 8),
          SelectableText(formatID(model.serverId.text), style: const TextStyle(
              fontSize: 22, height: 1.45, letterSpacing: .5, fontWeight: FontWeight.w600)),
        ])),
        SizedBox(height: 58, child: VerticalDivider(width: 48,
            color: ZhidieColors.text(context).withOpacity(.10))),
        Expanded(child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          _label(context, '临时密码 · 每次结束后刷新'),
          const SizedBox(height: 8),
          if (showPassword)
            Row(children: [
              Flexible(child: SizedBox(width: 160,
                  child: Text(_reveal ? model.serverPasswd.text : '●●●●●●',
                      style: const TextStyle(fontSize: 22, height: 1.45,
                          letterSpacing: .5, fontWeight: FontWeight.w600)))),
              const SizedBox(width: 12),
              IconButton(
                tooltip: _reveal ? '隐藏密码' : '显示密码',
                iconSize: 18, constraints: const BoxConstraints.tightFor(width: 32, height: 32),
                padding: EdgeInsets.zero,
                onPressed: () => setState(() => _reveal = !_reveal),
                icon: Icon(_reveal ? Icons.visibility_outlined : Icons.visibility_off_outlined),
              ),
              IconButton(
                tooltip: '刷新临时密码', icon: const Icon(Icons.refresh, size: 18),
                constraints: const BoxConstraints.tightFor(width: 32, height: 32),
                padding: EdgeInsets.zero,
                onPressed: () {
                  setState(() => _reveal = false);
                  bind.mainUpdateTemporaryPassword();
                },
              ),
            ])
          else
            Padding(padding: const EdgeInsets.only(top: 6), child: Text(
                stopped ? '服务未运行' : model.approveMode == 'click'
                    ? '仅允许点击确认' : '已启用固定密码验证',
                style: TextStyle(fontSize: 13, color: ZhidieColors.subText(context)))),
        ])),
      ]),
      if (model.approveMode != 'click' && model.verificationMethod != kUseTemporaryPassword)
        _permanentPasswordRow(context),
    ]));
  }

  // Only whether a permanent password is set is shown, never the password.
  Widget _permanentPasswordRow(BuildContext context) {
    final set = _permanentSet == true;
    return Container(
      margin: const EdgeInsets.only(top: 16),
      padding: const EdgeInsets.only(top: 10),
      decoration: BoxDecoration(border: Border(top: BorderSide(
          color: ZhidieColors.text(context).withOpacity(.08)))),
      child: Row(children: [
        Icon(Icons.key_outlined, size: 17, color: ZhidieColors.accent(context)),
        const SizedBox(width: 8),
        const Text('固定密码', style: TextStyle(fontSize: 13, fontWeight: FontWeight.w600)),
        const SizedBox(width: 10),
        Expanded(child: _label(context, _permanentSet == null ? ''
            : set ? '已设置 · 可随时用它连接本机'
            : '未设置 · 设置后可随时用它连接本机，不用每次问临时密码')),
        TextButton(
          onPressed: () => setPasswordDialog(notEmptyCallback: () {
            if (mounted) setState(() => _permanentSet = true);
          }),
          child: Text(set ? '修改' : '设置')),
      ]),
    );
  }

  Widget _connectionCard(BuildContext context) => _card(Column(
    crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      Text('连接其他设备', style: Theme.of(context).textTheme.titleMedium),
      const SizedBox(height: 16),
      Row(children: [
        Expanded(child: TextField(
          controller: _id,
          inputFormatters: [IDTextInputFormatter()],
          onSubmitted: (_) => _connect(),
          decoration: InputDecoration(hintText: '输入对方设备码',
              prefixIconConstraints: macStyle(context) == null
                  ? const BoxConstraints(minWidth: 40, minHeight: 44) : ZhidieMacStyle.inputIcon,
              prefixIcon: const Icon(Icons.desktop_windows_outlined)),
        )),
        const SizedBox(width: 12),
        SizedBox(height: macStyle(context) == null ? 44 : 32, width: 108,
            child: ElevatedButton(onPressed: _connect, child: const Text('连接'))),
      ]),
      AnimatedBuilder(animation: gFFI.recentPeersModel, builder: (context, _) {
        final peers = _remotePeers.take(6).toList();
        if (peers.isEmpty) return const SizedBox.shrink();
        return Padding(padding: const EdgeInsets.only(top: 16), child: Wrap(
          spacing: 8, runSpacing: 8,
          children: [for (final peer in peers) ActionChip(
            avatar: Icon(Icons.desktop_windows_outlined, size: 16,
                color: ZhidieColors.accent(context)),
            label: ConstrainedBox(constraints: const BoxConstraints(maxWidth: 170),
                child: Text(_peerName(peer), overflow: TextOverflow.ellipsis)),
            onPressed: () => connect(context, peer.id),
          )],
        ));
      }),
    ],
  ));

  Widget _recentList(BuildContext context) => AnimatedBuilder(
    animation: gFFI.recentPeersModel,
    builder: (context, _) {
      final peers = _remotePeers;
      if (peers.isEmpty) {
        return _card(Padding(padding: const EdgeInsets.all(36), child: Column(children: [
          Icon(Icons.history, size: 42, color: ZhidieColors.subText(context)),
          const SizedBox(height: 16),
          const Text('还没有连接记录'),
        ])));
      }
      final mac = macStyle(context);
      Widget row(Peer peer) => Row(children: [
          Icon(Icons.desktop_windows_outlined, size: mac == null ? 28 : 19,
              color: mac?.secondary ?? ZhidieColors.accent(context)),
          const SizedBox(width: 14),
          Expanded(child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Text(_peerName(peer), maxLines: 1, overflow: TextOverflow.ellipsis,
                style: const TextStyle(fontSize: 14, fontWeight: FontWeight.w600)),
            if (mac == null) const SizedBox(height: 4),
            Text([if (peer.alias.trim().isNotEmpty) formatID(peer.id),
                if (peer.platform.isNotEmpty) peer.platform].join(' · '),
                style: TextStyle(fontSize: mac == null ? 13 : 11, color: ZhidieColors.caption(context))),
          ])),
          TextButton(onPressed: () => connect(context, peer.id), child: const Text('连接')),
          PopupMenuButton<String>(
            tooltip: '更多操作', icon: const Icon(Icons.more_horiz),
            itemBuilder: (_) => const [PopupMenuItem(value: 'remove', child: Text('移除'))],
            onSelected: (_) async {
              await bind.mainRemovePeer(id: peer.id);
              bind.mainLoadRecentPeers();
            },
          ),
        ]);
      if (mac != null) {
        return ZhidieFrost(radius: 10, child: Column(children: [
          for (final (i, peer) in peers.indexed) ...[
            if (i > 0) const Divider(height: 1, indent: 46, endIndent: 12),
            Padding(padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 2),
                child: row(peer)),
          ],
        ]));
      }
      return Column(children: [for (final peer in peers)
        Padding(padding: const EdgeInsets.only(bottom: 10), child: _card(row(peer))),
      ]);
    },
  );

  Widget _label(BuildContext context, String text) => Text(text,
      style: TextStyle(fontSize: 13, color: ZhidieColors.caption(context)));

  Widget _footer(BuildContext context, IconData icon, String label) => Row(
    mainAxisSize: MainAxisSize.min,
    mainAxisAlignment: MainAxisAlignment.center, children: [
      Icon(icon, size: 16, color: ZhidieColors.caption(context)),
      const SizedBox(width: 8),
      Flexible(child: Text(label,
          style: TextStyle(fontSize: 12, height: 1.5, color: ZhidieColors.caption(context)))),
    ],
  );
}

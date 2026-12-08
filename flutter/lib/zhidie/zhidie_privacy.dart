import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart' show kIsWeb;
import 'package:flutter/material.dart';

import '../models/platform_model.dart';
import 'zhidie_dialog_style.dart' show zhidieDialogBarrierColor, zhidieDialogBlur;
import 'zhidie_glass.dart';
import 'zhidie_t3_bridge.dart' show ZhidieSegmented, showZhidieBridgeAudit;
import 'zhidie_theme.dart';

const _mono = TextStyle(fontFamily: 'Consolas', fontSize: 12, height: 1.45);

String _two(int v) => v.toString().padLeft(2, '0');
String zhidieShortTime(DateTime? t) => t == null
    ? '—' : '${_two(t.month)}-${_two(t.day)} ${_two(t.hour)}:${_two(t.minute)}';

/// What the panel knows about one cloud PC's bridge token
/// (mainZhidieBridgeTokens). The secret itself never reaches the UI; only an
/// 8-hex-digit fingerprint does.
class ZhidieBridgeToken {
  final String peerId, state, fingerprint, lastAction;
  final DateTime? created, expires, lastUsed;
  final bool cleanupPending, listening;
  const ZhidieBridgeToken({this.peerId = '', this.state = '', this.created,
      this.expires, this.lastUsed, this.fingerprint = '', this.lastAction = '',
      this.cleanupPending = false, this.listening = false});

  static DateTime? _ms(dynamic v) => v is int && v > 0
      ? DateTime.fromMillisecondsSinceEpoch(v) : null;

  factory ZhidieBridgeToken.fromJson(Map<String, dynamic> j) => ZhidieBridgeToken(
        peerId: j['peer_id'] as String? ?? '',
        state: j['state'] as String? ?? '',
        fingerprint: j['fingerprint'] as String? ?? '',
        created: _ms(j['created_ms']),
        expires: _ms(j['expires_ms']),
        lastUsed: _ms(j['last_used_ms']),
        lastAction: j['last_action'] as String? ?? '',
        cleanupPending: j['cleanup_pending'] == true,
        listening: j['listening'] == true,
      );

  bool get active => state == 'active';

  String get shortFingerprint => fingerprint.length == 8
      ? '${fingerprint.substring(0, 4)} ${fingerprint.substring(4)}'.toUpperCase()
      : fingerprint;

  /// Shown after 「立即断开」: the listener is off but the token still works.
  String? get disconnectedNote => active && !listening
      ? '已断开，令牌仍有效至 ${zhidieShortTime(expires)}；要让它彻底失效请点「立即作废」'
      : null;
}

const kZhidieTokenTtls = [('1h', null, '1 小时'), ('1d', null, '1 天'),
    ('7d', null, '7 天'), ('30d', null, '30 天')];

Widget _card(BuildContext context, {required IconData icon, required String title,
        String? subtitle, Widget? trailing, required List<Widget> children}) =>
    ZhidieFrost(radius: 18, child: Padding(
      padding: const EdgeInsets.fromLTRB(18, 16, 18, 16),
      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Row(children: [
          Icon(icon, size: 18, color: ZhidieColors.accent(context)),
          const SizedBox(width: 8),
          Text(title, style: TextStyle(fontSize: 15, fontWeight: FontWeight.w600,
              color: ZhidieColors.text(context))),
          const Spacer(),
          if (trailing != null) trailing,
        ]),
        if (subtitle != null) Padding(
          padding: const EdgeInsets.only(top: 6, left: 26),
          child: Text(subtitle, style: TextStyle(fontSize: 12.5, height: 1.55,
              color: ZhidieColors.subText(context)))),
        const SizedBox(height: 12),
        ...children,
      ]),
    ));

Widget _chip(String text, Color color) => Container(
      padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 2),
      decoration: BoxDecoration(color: color.withOpacity(.12),
          borderRadius: BorderRadius.circular(20)),
      child: Text(text, style: TextStyle(fontSize: 11.5, color: color,
          fontWeight: FontWeight.w600)),
    );

/// Panel A: one cloud PC's local-bridge token.
class ZhidieBridgeTokenView extends StatelessWidget {
  final ZhidieBridgeToken token;
  final String ttl;
  final ValueChanged<String>? onTtl;
  final VoidCallback? onRevoke, onRegenerate, onAudit;
  const ZhidieBridgeTokenView({Key? key, required this.token, this.ttl = '1d',
      this.onTtl, this.onRevoke, this.onRegenerate, this.onAudit}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    final sub = ZhidieColors.subText(context);
    final t = token;
    Widget fact(String label, String value, {bool mono = false}) => Padding(
          padding: const EdgeInsets.only(right: 22, bottom: 4),
          child: Text.rich(TextSpan(children: [
            TextSpan(text: '$label  ', style: TextStyle(color: sub)),
            TextSpan(text: value, style: mono ? _mono.copyWith(
                color: ZhidieColors.text(context)) : TextStyle(
                color: ZhidieColors.text(context))),
          ]), style: const TextStyle(fontSize: 12.5)),
        );
    return _card(context,
      icon: Icons.key_rounded,
      title: '本机桥令牌',
      subtitle: '云电脑上的智能体凭这个令牌访问本机。令牌只存在这台电脑和那台云电脑上，'
          '界面里只显示指纹。',
      trailing: Row(mainAxisSize: MainAxisSize.min, children: [
        if (t.cleanupPending) ...[
          _chip('云电脑侧待清理', ZhidieColors.orange), const SizedBox(width: 6)],
        switch (t.state) {
          'active' => _chip(t.listening ? '有效 · 已连接' : '有效', ZhidieColors.onlineText),
          'revoked' => _chip('已作废', ZhidieColors.danger),
          'expired' => _chip('已过期', ZhidieColors.subtitle),
          _ => _chip('未启用', ZhidieColors.subtitle),
        },
      ]),
      children: [
        Padding(padding: const EdgeInsets.only(left: 26), child: Column(
          crossAxisAlignment: CrossAxisAlignment.start, children: [
          Wrap(children: [
            fact('创建', zhidieShortTime(t.created)),
            fact('到期', zhidieShortTime(t.expires)),
            fact('最近使用', t.lastUsed == null ? (t.state.isEmpty ? '—' : '从未使用')
                : '${zhidieShortTime(t.lastUsed)}${t.lastAction.isEmpty ? '' : ' · ${t.lastAction}'}'),
            fact('指纹', t.fingerprint.isEmpty ? '—' : t.shortFingerprint,
                mono: t.fingerprint.isNotEmpty),
          ]),
          if (t.disconnectedNote != null) Padding(
            padding: const EdgeInsets.only(top: 4),
            child: Text(t.disconnectedNote!, style: const TextStyle(
                fontSize: 12.5, color: ZhidieColors.orange))),
          const SizedBox(height: 10),
          Row(children: [
            Text('有效期', style: TextStyle(fontSize: 12.5, color: sub)),
            const SizedBox(width: 10),
            SizedBox(width: 320, child: ZhidieSegmented<String>(
                value: ttl, options: kZhidieTokenTtls, onPick: onTtl)),
          ]),
          const SizedBox(height: 4),
          Text('重新生成后，新的有效期从那一刻算起，旧令牌立即失效。重新生成要先开启本机桥。',
              style: TextStyle(fontSize: 12, color: sub)),
          Wrap(spacing: 8, runSpacing: 8, children: [
            const SizedBox(width: double.infinity, height: 4),
            OutlinedButton(onPressed: onAudit, child: const Text('访问记录')),
            OutlinedButton(onPressed: onRegenerate, child: const Text('重新生成')),
            OutlinedButton(
              onPressed: t.active ? onRevoke : null,
              style: OutlinedButton.styleFrom(foregroundColor: ZhidieColors.danger),
              child: const Text('立即作废')),
          ]),
        ])),
      ],
    );
  }
}

class ZhidieCredentialItem {
  final String key, title, detail;
  final bool present;
  final String result; // '', 'removed', or the failure reason
  const ZhidieCredentialItem(this.key, this.title, this.detail,
      {this.present = false, this.result = ''});
}

/// Only key-type items are scanned, listed and cleared here; logins are not.
const kZhidieKeyItems = ['ssh_keys', 'git_credentials', 'api_keys', 'bridge'];

IconData _credentialIcon(String key) => switch (key) {
      'ssh_keys' => Icons.vpn_key_outlined,
      'git_credentials' => Icons.merge_type_rounded,
      'api_keys' => Icons.password_rounded,
      _ => Icons.link_rounded,
    };

String zhidieCredentialTitle(String key, String label) => switch (key) {
      'api_keys' => 'API 密钥（环境变量）',
      _ => label,
    };

class ZhidiePrivacyView extends StatelessWidget {
  final List<(String, String)> devices; // (id, name)
  final String deviceId;
  final ValueChanged<String> onDevice;
  final DateTime? leaseEnds;
  final ZhidieBridgeToken token;
  final VoidCallback onManageToken, onCloseAllBridges;
  final List<ZhidieCredentialItem> credentials;
  final Widget? cleanup; // ZhidieCleanupView
  final DateTime? scannedAt;
  final bool scanning, clearing, canClear;
  final String credentialError, visitsStatus;
  final VoidCallback onScan, onClearAll;
  final ValueChanged<ZhidieCredentialItem> onClear;
  final ValueChanged<String> onOpenUrl;
  final List<(DateTime, String, Duration)> supportVisits;

  const ZhidiePrivacyView({Key? key, required this.devices,
      required this.deviceId, required this.onDevice, this.leaseEnds,
      required this.token, required this.onManageToken,
      required this.onCloseAllBridges, required this.credentials,
      this.scannedAt, this.scanning = false, this.clearing = false,
      this.canClear = true,
      this.credentialError = '', this.visitsStatus = '', required this.onScan,
      required this.onClearAll, required this.onClear, required this.onOpenUrl,
      required this.supportVisits, this.cleanup}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    final sub = ZhidieColors.subText(context);
    final text = ZhidieColors.text(context);
    final ends = leaseEnds;
    final soon = ends != null && ends.difference(DateTime.now()).inDays < 3;
    final keys = credentials.where((c) => kZhidieKeyItems.contains(c.key)).toList();
    final present = keys.where((c) => c.present).toList();
    final removed = keys.where((c) => c.result == 'removed').length;
    final failed = keys.where((c) =>
        c.result.isNotEmpty && c.result != 'removed').toList();

    Widget revoke(String name, String what, List<(String, String)> links) => Padding(
      padding: const EdgeInsets.only(left: 26, bottom: 12),
      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Text(name, style: TextStyle(fontSize: 13.5, fontWeight: FontWeight.w600,
            color: text)),
        const SizedBox(height: 2),
        Text(what, style: TextStyle(fontSize: 12.5, height: 1.5, color: sub)),
        Wrap(spacing: 4, children: [
          for (final (label, url) in links)
            TextButton.icon(onPressed: () => onOpenUrl(url),
                icon: const Icon(Icons.open_in_new_rounded, size: 14),
                label: Text(label)),
        ]),
      ]),
    );

    return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      Row(children: [
        Text('密钥与隐私', style: TextStyle(fontSize: 20,
            fontWeight: FontWeight.w700, color: text)),
        const Spacer(),
        ZhidieStopAllBridgesButton(
          interval: const Duration(seconds: 3),
          onPressed: onCloseAllBridges,
        ),
      ]),
      const SizedBox(height: 6),
      Text('退租前可清理云电脑上的密钥和个人文件。',
          style: TextStyle(fontSize: 12.5, color: sub)),
      const SizedBox(height: 12),
      Align(alignment: Alignment.centerLeft, child: SizedBox(
        width: 150.0 * devices.length,
        child: ZhidieSegmented<String>(value: deviceId, onPick: onDevice,
            options: [for (final (id, name) in devices) (id, Icons.cloud_outlined, name)]),
      )),
      const SizedBox(height: 14),
      if (soon) ...[
        ZhidieFrost(radius: 14, child: Container(
          decoration: BoxDecoration(borderRadius: BorderRadius.circular(14),
              border: Border.all(color: ZhidieColors.orange.withOpacity(.5))),
          padding: const EdgeInsets.fromLTRB(14, 10, 14, 10),
          child: Row(children: [
            const Icon(Icons.event_busy_rounded, size: 18, color: ZhidieColors.orange),
            const SizedBox(width: 10),
            Expanded(child: Text(
                '这台云电脑 ${ends.month} 月 ${ends.day} 日到期，到期后不会自动删除任何数据。'
                '退租前请清除下面列出的密钥并到官方页面撤销，或请客服协助。', style: TextStyle(fontSize: 13, color: text))),
          ]),
        )),
        const SizedBox(height: 14),
      ],
      _card(context,
        icon: Icons.key_rounded, title: '本机桥令牌',
        trailing: token.active ? _chip('有效 · 指纹 ${token.shortFingerprint}',
            ZhidieColors.onlineText) : _chip('未启用', ZhidieColors.subtitle),
        children: [Padding(padding: const EdgeInsets.only(left: 26), child: Row(children: [
          Expanded(child: Text(token.active
              ? '到期 ${zhidieShortTime(token.expires)}，最近使用 ${zhidieShortTime(token.lastUsed)}'
              : '这台云电脑现在不能访问本机。',
              style: TextStyle(fontSize: 12.5, color: sub))),
          TextButton(onPressed: onManageToken, child: const Text('管理令牌')),
        ]))],
      ),
      const SizedBox(height: 14),
      _card(context,
        icon: Icons.manage_search_rounded, title: '开发密钥（没配过可忽略）',
        subtitle: '只查 SSH 私钥、Git 凭据、API 密钥和本机桥令牌，不碰各软件的登录。'
            '扫描只看有没有，不读取、不上传内容；清除后，用到这些密钥的地方要重新配置。',
        trailing: FilledButton.icon(onPressed: scanning || clearing ? null : onScan,
            icon: const Icon(Icons.radar_rounded, size: 16),
            label: Text(scanning ? '正在扫描…' : clearing ? '正在清除…' : scannedAt == null ? '扫描' : '重新扫描')),
        children: [
          if (credentialError.isNotEmpty)
            Text(credentialError, style: const TextStyle(color: ZhidieColors.danger)),
          if (scannedAt == null)
            Padding(padding: const EdgeInsets.only(left: 26),
              child: Text('还没有扫描过。', style: TextStyle(fontSize: 12.5, color: sub)))
          else ...[
            if (keys.isEmpty)
              Padding(padding: const EdgeInsets.only(left: 26),
                child: Text('云电脑上没有发现这几类密钥。',
                    style: TextStyle(fontSize: 12.5, color: sub))),
            for (final c in keys)
              Container(
                height: 40,
                padding: const EdgeInsets.only(left: 26),
                child: Row(children: [
                  Icon(_credentialIcon(c.key), size: 17,
                      color: c.present ? ZhidieColors.accent(context) : sub),
                  const SizedBox(width: 10),
                  SizedBox(width: 240, child: Text(zhidieCredentialTitle(c.key, c.title),
                      maxLines: 1, overflow: TextOverflow.ellipsis,
                      style: TextStyle(fontSize: 13, color: c.present ? text : sub))),
                  Expanded(child: Text(c.detail, maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(fontSize: 12, color: sub))),
                  SizedBox(width: 84, child: Align(alignment: Alignment.centerRight,
                    child: c.result == 'removed' ? _chip('已清除', ZhidieColors.onlineText)
                        : c.result.isNotEmpty ? _chip('清除失败', ZhidieColors.danger)
                        : c.present ? TextButton(onPressed: !canClear || scanning || clearing ? null : () => onClear(c),
                            style: TextButton.styleFrom(foregroundColor: ZhidieColors.danger),
                            child: const Text('清除'))
                        : Text('未发现', style: TextStyle(fontSize: 12, color: sub)))),
                ]),
              ),
            if (removed > 0)
              Padding(padding: const EdgeInsets.only(left: 26, top: 6),
                child: Text('已清除 $removed 项。', style: const TextStyle(
                    fontSize: 12.5, color: ZhidieColors.onlineText))),
            for (final f in failed)
              Padding(padding: const EdgeInsets.only(left: 26, top: 4),
                child: SelectableText('「${f.title}」没清掉：${f.result}',
                    style: const TextStyle(fontSize: 12.5, color: ZhidieColors.danger))),
            Padding(
              padding: const EdgeInsets.only(left: 26, top: 10),
              child: Row(children: [
                Text('扫描于 ${zhidieShortTime(scannedAt)}',
                    style: TextStyle(fontSize: 12, color: sub)),
                const Spacer(),
                OutlinedButton(
                  onPressed: !canClear || present.isEmpty || scanning || clearing ? null : onClearAll,
                  style: OutlinedButton.styleFrom(foregroundColor: ZhidieColors.danger),
                  child: Text(present.isEmpty ? '没有需要清除的密钥' : '全部清除（${present.length} 项密钥）')),
              ]),
            ),
          ],
        ],
      ),
      if (cleanup != null) ...[const SizedBox(height: 14), cleanup!],
      const SizedBox(height: 14),
      _card(context,
        icon: Icons.gpp_maybe_outlined, title: '到源头撤销',
        subtitle: '删掉云电脑上的文件，只能防止以后再被用到。如果密钥可能已经被复制走，'
            '到官方页面撤销这个密钥，复制走的那份才会失效。',
        children: [
          revoke('Anthropic（Claude）', '用 API 密钥的，在控制台删除密钥。',
              [('管理 API 密钥', 'https://console.anthropic.com/settings/keys')]),
          revoke('OpenAI（ChatGPT / Codex）', '用 API 密钥的，在平台删除密钥。',
              [('管理 API 密钥', 'https://platform.openai.com/api-keys')]),
          revoke('GitHub', '删除不再用的 SSH 密钥和访问令牌。',
              [('SSH 密钥', 'https://github.com/settings/keys'),
               ('访问令牌', 'https://github.com/settings/tokens')]),
        ],
      ),
      const SizedBox(height: 14),
      _card(context,
        icon: Icons.support_agent_rounded, title: '客服访问记录',
        subtitle: '本次租期内，客服连到这台云电脑的时间和时长。',
        trailing: Text('「允许客服远程调试」开关在云电脑的知迭窗口里',
            style: TextStyle(fontSize: 12, color: sub)),
        children: [
          if (supportVisits.isEmpty)
            Padding(padding: const EdgeInsets.only(left: 26),
              child: Text(visitsStatus.isEmpty ? '本次租期内客服没有连过这台云电脑。' : visitsStatus,
                  style: TextStyle(fontSize: 12.5, color: sub)))
          else
            for (final (at, who, length) in supportVisits)
              Padding(
                padding: const EdgeInsets.only(left: 26, bottom: 6),
                child: Row(children: [
                  SizedBox(width: 110, child: Text(zhidieShortTime(at),
                      style: _mono.copyWith(color: sub))),
                  SizedBox(width: 120, child: Text(who,
                      style: TextStyle(fontSize: 13, color: text))),
                  Text(length.inMinutes < 1 ? '不到 1 分钟' : '${length.inMinutes} 分钟',
                      style: TextStyle(fontSize: 12.5, color: sub)),
                ]),
              ),
        ],
      ),
    ]);
  }
}

List<ZhidieBridgeToken> zhidieReadBridgeTokens() {
  try {
    final json = jsonDecode(bind.mainZhidieBridgeTokens());
    if (json is List) {
      return [
        for (final item in json)
          if (item is Map<String, dynamic>) ZhidieBridgeToken.fromJson(item),
      ];
    }
  } catch (_) {}
  return const [];
}

ZhidieBridgeToken? zhidieBridgeTokenFor(String peerId) {
  for (final token in zhidieReadBridgeTokens()) {
    if (token.peerId == peerId) return token;
  }
  return null;
}

Future<bool> zhidieConfirm(BuildContext context, {required String title,
    required String text, required String action}) async {
  final ok = await showDialog<bool>(
    context: context,
    barrierColor: zhidieDialogBarrierColor(Colors.black54),
    builder: (context) => zhidieDialogBlur(AlertDialog(
      title: Text(title),
      content: SizedBox(width: 400, child: Text(text,
          style: const TextStyle(fontSize: 13.5, height: 1.6))),
      actions: [
        OutlinedButton(onPressed: () => Navigator.of(context).pop(false),
            child: const Text('取消')),
        FilledButton(
          style: FilledButton.styleFrom(backgroundColor: ZhidieColors.danger),
          onPressed: () => Navigator.of(context).pop(true),
          child: Text(action)),
      ],
    )),
  );
  return ok == true;
}

/// Revoking only invalidates the token on this PC; the cloud PC keeps its
/// bridge config.
Future<bool> zhidieConfirmTokenRevoke(BuildContext context) =>
    zhidieConfirm(context, title: '立即作废这台云电脑的令牌？',
        text: '云电脑上的智能体马上就不能再访问本机。令牌只在这台电脑上作废，'
            '云电脑上的本机桥配置不会删除。之后要再用，需要重新授权。',
        action: '立即作废');

class ZhidieStopAllBridgesButton extends StatefulWidget {
  final Duration interval;
  final VoidCallback onPressed;
  final ButtonStyle? style;

  const ZhidieStopAllBridgesButton({
    super.key,
    required this.interval,
    required this.onPressed,
    this.style,
  });

  @override
  State<ZhidieStopAllBridgesButton> createState() => _StopAllBridgesButtonState();
}

class _StopAllBridgesButtonState extends State<ZhidieStopAllBridgesButton> {
  bool _visible = false;
  Timer? _poll;

  @override
  void initState() {
    super.initState();
    if (kIsWeb) return;
    _visible = _anythingToStop();
    _poll = Timer.periodic(widget.interval, (_) {
      final visible = _anythingToStop();
      if (visible != _visible) setState(() => _visible = visible);
    });
  }

  bool _anythingToStop() {
    try {
      final status = jsonDecode(bind.mainZhidieBridgeStatus()) as Map;
      if (status['on'] as bool) return true;
      final tasks = status['background_tasks'];
      if (tasks is List && tasks.any((task) => task is Map && task['status'] == 'running')) {
        return true;
      }
      final tokens = jsonDecode(bind.mainZhidieBridgeTokens()) as List;
      return tokens.any((token) => (token['state'] as String) == 'active');
    } catch (_) {
      return true;
    }
  }

  @override
  void dispose() {
    _poll?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => _visible
      ? OutlinedButton.icon(
          onPressed: widget.onPressed,
          style: widget.style ??
              OutlinedButton.styleFrom(foregroundColor: ZhidieColors.danger),
          icon: const Icon(Icons.power_settings_new_rounded, size: 16),
          label: const Text('关闭全部本机桥'))
      : const SizedBox.shrink();
}

/// 「关闭全部本机桥」: revokes every cloud PC's token and stops the listener.
Future<String?> zhidieStopAllBridges(BuildContext context) async {
  if (!await zhidieConfirm(context, title: '关闭全部本机桥？',
      text: '所有云电脑的本机桥令牌都会立即作废，本机桥也会关闭。之后要再用，需要重新授权。',
      action: '全部关闭')) {
    return null;
  }
  return bind.mainZhidieBridgeStopAll();
}

/// The token panel for one cloud PC, shown once it has a token.
class ZhidieBridgeTokenPanel extends StatefulWidget {
  final String deviceId;
  final ValueChanged<String> onError;
  const ZhidieBridgeTokenPanel(
      {Key? key, required this.deviceId, required this.onError})
      : super(key: key);

  @override
  State<ZhidieBridgeTokenPanel> createState() => _ZhidieBridgeTokenPanelState();
}

class _ZhidieBridgeTokenPanelState extends State<ZhidieBridgeTokenPanel> {
  ZhidieBridgeToken? _token;
  var _ttl = '1d';
  Timer? _poll;

  @override
  void initState() {
    super.initState();
    _read();
    _poll = Timer.periodic(const Duration(seconds: 3), (_) => _read());
  }

  @override
  void dispose() {
    _poll?.cancel();
    super.dispose();
  }

  void _read() {
    if (!mounted) return;
    setState(() => _token = zhidieBridgeTokenFor(widget.deviceId));
  }

  Future<void> _revoke() async {
    if (!await zhidieConfirmTokenRevoke(context)) return;
    final error = bind.mainZhidieBridgeTokenRevoke(peerId: widget.deviceId);
    if (error.isNotEmpty) widget.onError(error);
    _read();
  }

  void _rotate() {
    final error = bind.mainZhidieBridgeTokenRotate(peerId: widget.deviceId, ttl: _ttl);
    if (error.isNotEmpty) widget.onError(error);
    _read();
  }

  @override
  Widget build(BuildContext context) {
    final token = _token;
    if (token == null) return const SizedBox.shrink();
    return Padding(
      padding: const EdgeInsets.only(top: 10),
      child: ZhidieBridgeTokenView(token: token, ttl: _ttl,
          onTtl: (v) => setState(() => _ttl = v),
          onAudit: () => showZhidieBridgeAudit(context),
          onRevoke: _revoke,
          onRegenerate: token.state.isEmpty ? null : _rotate),
    );
  }
}

String zhidieSize(int bytes) {
  if (bytes < 1024) return '$bytes B';
  const units = ['KB', 'MB', 'GB', 'TB'];
  var value = bytes / 1024;
  var i = 0;
  while (value >= 1024 && i < units.length - 1) {
    value /= 1024;
    i++;
  }
  return '${value < 10 ? value.toStringAsFixed(1) : value.round()} ${units[i]}';
}

/// One category of personal data on the cloud PC.
class ZhidieCleanupItem {
  final String key, label, note;
  final int count, bytes;
  final bool skipped; // e.g. redirected to OneDrive: never deleted
  const ZhidieCleanupItem(this.key, this.label,
      {this.count = 0, this.bytes = 0, this.note = '', this.skipped = false});
}

/// Reads mainZhidieCleanupResult / mainZhidieHostCleanupResult.
(String, List<ZhidieCleanupItem>, Map<String, ZhidieCleanupDone>)
    zhidieParseCleanupResult(String json) {
  try {
    final m = jsonDecode(json) as Map<String, dynamic>;
    final items = [
      for (final i in (m['items'] as List? ?? const []).cast<Map<String, dynamic>>())
        ZhidieCleanupItem('${i['key']}', '${i['label']}',
            count: (i['count'] as num?)?.toInt() ?? 0,
            bytes: (i['bytes'] as num?)?.toInt() ?? 0,
            note: '${i['note'] ?? ''}', skipped: i['skipped'] == true),
    ];
    final done = {
      for (final d in (m['done'] as List? ?? const []).cast<Map<String, dynamic>>())
        '${d['key']}': ZhidieCleanupDone((d['removed'] as num?)?.toInt() ?? 0,
            (d['failed'] as num?)?.toInt() ?? 0, '${d['note'] ?? ''}'),
    };
    return ('${m['state'] ?? ''}', items, done);
  } catch (_) {
    return ('failed', const [], const {});
  }
}

/// What happened to one category after cleaning.
class ZhidieCleanupDone {
  final int removed, failed;
  final String note;
  const ZhidieCleanupDone(this.removed, this.failed, [this.note = '']);
}

/// 「清理个人数据」: files and traces only; every login stays.
class ZhidieCleanupView extends StatelessWidget {
  final List<ZhidieCleanupItem> items;
  final Set<String> selected;
  final Map<String, ZhidieCleanupDone> done;
  final DateTime? scannedAt;
  final bool scanning, cleaning;
  final String error;
  final VoidCallback? onScan, onClean;
  final ValueChanged<String>? onToggle;
  final String title, subtitle;
  /// Shown as 「全选」/「取消全选」 next to the clean button when set.
  final VoidCallback? onSelectAll;
  final bool allSelected;
  /// Headed sections by category key, in order; keys in no section are
  /// listed last under 「其他」. Null lists every item flat.
  final List<(String, List<String>)>? groups;
  const ZhidieCleanupView({Key? key, required this.items,
      required this.selected, this.done = const {}, this.scannedAt,
      this.scanning = false, this.cleaning = false, this.error = '',
      this.onScan, this.onClean, this.onToggle,
      this.title = '清理个人数据',
      this.subtitle = '只删文件和使用痕迹，微信、浏览器、Claude 等登录都保留；不删上面的密钥。',
      this.onSelectAll, this.allSelected = false, this.groups}) : super(key: key);

  List<(String, List<ZhidieCleanupItem>)> _grouped() {
    final placed = <String>{};
    final out = <(String, List<ZhidieCleanupItem>)>[];
    for (final (heading, keys) in groups!) {
      final members = [for (final k in keys) ...items.where((i) => i.key == k)];
      placed.addAll(keys);
      if (members.isNotEmpty) out.add((heading, members));
    }
    final rest = items.where((i) => !placed.contains(i.key)).toList();
    if (rest.isNotEmpty) out.add(('其他', rest));
    return out;
  }

  @override
  Widget build(BuildContext context) {
    final sub = ZhidieColors.subText(context);
    final text = ZhidieColors.text(context);
    final picked = items.where((i) => selected.contains(i.key)).toList();
    final total = picked.fold<int>(0, (sum, i) => sum + i.bytes);
    final busy = scanning || cleaning;
    Widget row(ZhidieCleanupItem item) => Padding(
          padding: const EdgeInsets.only(left: 16),
          child: Row(children: [
            Checkbox(
              value: selected.contains(item.key),
              onChanged: busy || item.skipped || item.count == 0 || onToggle == null
                  ? null : (_) => onToggle!(item.key)),
            SizedBox(width: 180, child: Text(item.label, style: TextStyle(
                fontSize: 13, color: item.count == 0 || item.skipped ? sub : text))),
            SizedBox(width: 150, child: Text(item.skipped ? '自动跳过'
                : item.count == 0 ? '无内容' : '${item.count} 项 · ${zhidieSize(item.bytes)}',
                style: TextStyle(fontSize: 12.5, color: sub))),
            Expanded(child: _doneOrNote(context, item, done[item.key])),
          ]),
        );
    return _card(context,
      icon: Icons.cleaning_services_outlined, title: title,
      subtitle: subtitle,
      trailing: FilledButton.icon(onPressed: busy ? null : onScan,
          icon: const Icon(Icons.radar_rounded, size: 16),
          label: Text(scanning ? '正在扫描…' : scannedAt == null ? '扫描' : '重新扫描')),
      children: [
        if (scannedAt == null)
          Padding(padding: const EdgeInsets.only(left: 26),
            child: Text('先扫描，看看每一类有多少。扫描只统计数量和大小，不删除任何东西。',
                style: TextStyle(fontSize: 12.5, color: sub)))
        else ...[
          if (groups == null)
            for (final item in items) row(item)
          else
            for (final (heading, members) in _grouped()) ...[
              Padding(padding: const EdgeInsets.only(left: 26, top: 10, bottom: 2),
                child: Text(heading, style: TextStyle(fontSize: 12.5,
                    fontWeight: FontWeight.w600, color: text))),
              for (final item in members) row(item),
            ],
          Padding(
            padding: const EdgeInsets.only(left: 26, top: 10),
            child: Row(children: [
              Expanded(child: Text('默认一项都不勾。删除后无法恢复；被软件占用的文件会跳过并列出。',
                  style: TextStyle(fontSize: 12, color: sub))),
              if (onSelectAll != null) ...[
                TextButton(onPressed: busy ? null : onSelectAll,
                    child: Text(allSelected ? '取消全选' : '全选')),
                const SizedBox(width: 8),
              ],
              OutlinedButton(
                onPressed: picked.isEmpty || busy ? null : onClean,
                style: OutlinedButton.styleFrom(foregroundColor: ZhidieColors.danger),
                child: Text(cleaning ? '正在清理…' : picked.isEmpty ? '先勾选要清理的类别'
                    : '清理所选（${picked.length} 类，${zhidieSize(total)}）')),
            ]),
          ),
        ],
        if (error.isNotEmpty)
          Padding(padding: const EdgeInsets.only(left: 26, top: 4),
            child: SelectableText(error, style: const TextStyle(
                fontSize: 12.5, color: ZhidieColors.danger))),
      ],
    );
  }

  Widget _doneOrNote(BuildContext context, ZhidieCleanupItem item,
      ZhidieCleanupDone? result) {
    final style = TextStyle(fontSize: 12, color: ZhidieColors.subText(context));
    if (result != null) {
      final parts = [
        if (result.removed > 0) '已删 ${result.removed} 项',
        if (result.failed > 0) '${result.failed} 项未删掉',
        if (result.note.isNotEmpty) result.note,
      ];
      return Text(parts.isEmpty ? '没有可删的' : parts.join('，'),
          maxLines: 2, overflow: TextOverflow.ellipsis,
          style: style.copyWith(color: result.failed > 0
              ? ZhidieColors.orange : ZhidieColors.onlineText));
    }
    return Text(item.note, maxLines: 2, overflow: TextOverflow.ellipsis, style: style);
  }
}

/// The second click: names what goes and that it can't be undone.
Future<bool> zhidieConfirmCleanup(BuildContext context, String deviceName,
    List<ZhidieCleanupItem> picked, {String? title}) async {
  final total = picked.fold<int>(0, (sum, i) => sum + i.bytes);
  final ok = await showDialog<bool>(
    context: context,
    barrierColor: zhidieDialogBarrierColor(Colors.black54),
    builder: (context) => zhidieDialogBlur(AlertDialog(
      title: Text(title ?? '删除「$deviceName」上的这些个人数据？'),
      content: SizedBox(width: 420, child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          for (final item in picked)
            Padding(padding: const EdgeInsets.only(bottom: 4), child: Text(
                '· ${item.label}：${item.count} 项，${zhidieSize(item.bytes)}',
                style: const TextStyle(fontSize: 13.5))),
          const SizedBox(height: 8),
          Text('共 ${zhidieSize(total)}，删除后无法恢复。',
              style: const TextStyle(fontSize: 13, height: 1.6,
                  color: ZhidieColors.danger)),
          Text('各账号登录、软件设置和同步盘里的文件夹不会删。',
              style: TextStyle(fontSize: 13, height: 1.6,
                  color: ZhidieColors.subText(context))),
        ],
      )),
      actions: [
        OutlinedButton(onPressed: () => Navigator.of(context).pop(false),
            child: const Text('取消')),
        OutlinedButton(
          style: OutlinedButton.styleFrom(foregroundColor: ZhidieColors.danger,
              backgroundBuilder: zhidieDangerButtonLayer),
          onPressed: () => Navigator.of(context).pop(true),
          child: const Text('永久删除')),
      ],
    )),
  );
  return ok == true;
}

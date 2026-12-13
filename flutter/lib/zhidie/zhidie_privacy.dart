import 'dart:convert';

import 'package:flutter/material.dart';

import 'zhidie_dialog_style.dart' show zhidieDialogBarrierColor, zhidieDialogBlur;
import 'zhidie_glass.dart';
import 'zhidie_theme.dart';

const _mono = TextStyle(fontFamily: 'Consolas', fontSize: 13, height: 1.45);

String _two(int v) => v.toString().padLeft(2, '0');
String zhidieShortTime(DateTime? t) => t == null
    ? '—' : '${_two(t.month)}-${_two(t.day)} ${_two(t.hour)}:${_two(t.minute)}';

Widget _card(BuildContext context, {required IconData icon, required String title,
        String? subtitle, Widget? trailing, required List<Widget> children}) =>
    ZhidieFrost(radius: 16, child: Padding(
      padding: const EdgeInsets.all(16),
      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Row(children: [
          Icon(icon, size: 18, color: ZhidieColors.accent(context)),
          const SizedBox(width: 8),
          Expanded(child: Text(title, style: Theme.of(context).textTheme.titleMedium)),
          if (trailing != null) trailing,
        ]),
        if (subtitle != null) Padding(
          padding: const EdgeInsets.only(top: 6, left: 26),
          child: Text(subtitle, style: TextStyle(fontSize: 13, height: 1.55,
              color: ZhidieColors.caption(context)))),
        const SizedBox(height: 12),
        ...children,
      ]),
    ));

Widget _chip(String text, Color color) => Container(
      padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 2),
      decoration: BoxDecoration(color: color.withOpacity(.12),
          borderRadius: BorderRadius.circular(20)),
      child: Text(text, style: TextStyle(fontSize: 12, color: color,
          fontWeight: FontWeight.w600)),
    );

/// Panel A: one cloud PC's local-bridge token.
class ZhidieCredentialItem {
  final String key, title, detail;
  final bool present;
  final String result; // '', 'removed', or the failure label (reason in detail)
  bool get failed => result.isNotEmpty && result != 'removed';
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
  final List<ZhidieCredentialItem> credentials;
  final Widget? cleanup; // ZhidieCleanupView
  final DateTime? scannedAt;
  final bool scanning, clearing, canClear;
  final String credentialError, visitsStatus;
  final VoidCallback onScan, onClearAll;
  final VoidCallback? onRetryVisits;
  final ValueChanged<ZhidieCredentialItem> onClear;
  final List<(DateTime, String, Duration)> supportVisits;

  const ZhidiePrivacyView({Key? key, required this.devices,
      required this.deviceId, required this.onDevice, this.leaseEnds,
      required this.credentials,
      this.scannedAt, this.scanning = false, this.clearing = false,
      this.canClear = true,
      this.credentialError = '', this.visitsStatus = '', required this.onScan,
      required this.onClearAll, required this.onClear,
      required this.supportVisits, this.onRetryVisits, this.cleanup}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    final sub = ZhidieColors.caption(context);
    final text = ZhidieColors.text(context);
    final danger = ZhidieColors.dangerText(context);
    final positive = ZhidieColors.positiveText(context);
    final ends = leaseEnds;
    final soon = ends != null && ends.isAfter(DateTime.now()) &&
        ends.difference(DateTime.now()).inDays < 3;
    final keys = credentials.where((c) => kZhidieKeyItems.contains(c.key)).toList();
    final present = keys.where((c) => c.present).toList();
    final removed = keys.where((c) => c.result == 'removed').length;
    final failed = keys.where((c) => c.failed).toList();

    return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      Text('密钥与隐私', style: Theme.of(context).textTheme.headlineSmall),
      const SizedBox(height: 6),
      Text('退租前可清理云电脑上的密钥和个人文件。',
          style: TextStyle(fontSize: 13, height: 1.55, color: sub)),
      const SizedBox(height: 12),
      Align(alignment: Alignment.centerLeft,
        child: _DeviceSelector<String>(value: deviceId, onPick: onDevice,
            options: [for (final (id, name) in devices) (id, Icons.cloud_outlined, name)]),
      ),
      const SizedBox(height: 16),
      if (soon) ...[
        Container(
          decoration: BoxDecoration(borderRadius: BorderRadius.circular(12),
              color: ZhidieColors.warning(context).withOpacity(.08),
              border: Border.all(color: ZhidieColors.warning(context)
                  .withOpacity(ZhidieColors.isDark(context) ? .30 : .40))),
          padding: const EdgeInsets.fromLTRB(14, 10, 14, 10),
          child: Row(children: [
            Icon(Icons.event_busy_rounded, size: 18, color: ZhidieColors.warningText(context)),
            const SizedBox(width: 10),
            Expanded(child: Text(
                '这台云电脑 ${ends.month} 月 ${ends.day} 日到期，到期后不会自动删除任何数据。'
                '退租前请清除下面列出的密钥，或请客服协助。', style: TextStyle(fontSize: 13, color: text))),
          ]),
        ),
        const SizedBox(height: 16),
      ],
      _card(context,
        icon: Icons.manage_search_rounded, title: '开发密钥（没配过可忽略）',
        subtitle: '只查 SSH 私钥、Git 凭据、API 密钥和本机桥令牌，不碰各软件的登录。'
            '扫描会在云电脑上读取 SSH 文件头和相关配置，不上传密钥内容。清除后，用到这些密钥的地方要重新配置。',
        trailing: FilledButton.icon(onPressed: scanning || clearing ? null : onScan,
            icon: const Icon(Icons.radar_rounded, size: 16),
            label: Text(scanning ? '正在扫描…' : clearing ? '正在清除…' : scannedAt == null ? '扫描' : '重新扫描')),
        children: [
          if (credentialError.isNotEmpty)
            Text(credentialError, style: TextStyle(color: danger)),
          if (scannedAt == null)
            Padding(padding: const EdgeInsets.only(left: 26),
              child: Text(credentialError.isEmpty ? '还没有扫描过。' : '暂无扫描结果。',
                  style: TextStyle(fontSize: 12.5, color: sub)))
          else ...[
            if (keys.isEmpty && credentialError.isEmpty)
              Padding(padding: const EdgeInsets.only(left: 26),
                child: Text('云电脑上没有发现这几类密钥。',
                    style: TextStyle(fontSize: 12.5, color: sub))),
            for (final c in keys)
              Container(
                constraints: const BoxConstraints(minHeight: 40),
                margin: const EdgeInsets.only(left: 26),
                decoration: BoxDecoration(border: Border(bottom: BorderSide(
                    color: ZhidieColors.isDark(context)
                        ? ZhidieColors.darkDivider : text.withOpacity(.10)))),
                child: Row(children: [
                  Icon(_credentialIcon(c.key), size: 18,
                      color: c.present ? ZhidieColors.accent(context) : sub),
                  const SizedBox(width: 8),
                  SizedBox(width: 176, child: Text(zhidieCredentialTitle(c.key, c.title),
                      maxLines: 1, overflow: TextOverflow.ellipsis,
                      style: TextStyle(fontSize: 13, color: c.present ? text : sub))),
                  Expanded(child: Text(c.failed ? '' : c.detail, maxLines: 2,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(fontSize: 13, color: sub))),
                  SizedBox(width: 84, child: Align(alignment: Alignment.centerRight,
                    child: c.result == 'removed' ? _chip('已清除', positive)
                        : c.failed ? _chip(c.result, danger)
                        : c.present ? TextButton(onPressed: !canClear || scanning || clearing ? null : () => onClear(c),
                            style: TextButton.styleFrom(foregroundColor: danger),
                            child: const Text('清除'))
                        : Text('未发现', style: TextStyle(fontSize: 12, color: sub)))),
                ]),
              ),
            if (removed > 0)
              Padding(padding: const EdgeInsets.only(left: 26, top: 6),
                child: Text('已清除 $removed 类密钥。', style: TextStyle(
                    fontSize: 13, color: positive))),
            for (final f in failed)
              Padding(padding: const EdgeInsets.only(left: 26, top: 4),
                child: SelectableText('「${f.title}」${f.result}：${f.detail}',
                    style: TextStyle(fontSize: 13, color: danger))),
            Padding(
              padding: const EdgeInsets.only(left: 26, top: 10),
              child: Row(children: [
                Text('扫描于 ${zhidieShortTime(scannedAt)}',
                    style: TextStyle(fontSize: 12, color: sub)),
                const Spacer(),
                OutlinedButton(
                  onPressed: !canClear || present.isEmpty || scanning || clearing ? null : onClearAll,
                  style: OutlinedButton.styleFrom(foregroundColor: danger),
                  child: Text(present.isNotEmpty ? '全部清除（${present.length} 类密钥）'
                      : failed.isNotEmpty || credentialError.isNotEmpty
                          ? '请重新扫描' : '没有需要清除的密钥')),
              ]),
            ),
          ],
        ],
      ),
      if (cleanup != null) ...[const SizedBox(height: 16), cleanup!],
      const SizedBox(height: 16),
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
                padding: const EdgeInsets.only(left: 26, bottom: 8),
                child: Row(children: [
                  SizedBox(width: 110, child: Text(zhidieShortTime(at),
                      style: _mono.copyWith(color: sub))),
                  SizedBox(width: 120, child: Text(who,
                      style: TextStyle(fontSize: 13, color: text))),
                  Text(length.inMinutes < 1 ? '不到 1 分钟' : '${length.inMinutes} 分钟',
                      style: TextStyle(fontSize: 13, color: sub)),
                ]),
              ),
          if (onRetryVisits != null)
            Padding(padding: const EdgeInsets.only(left: 26),
              child: TextButton(onPressed: onRetryVisits, child: const Text('重新加载'))),
        ],
      ),
    ]);
  }
}

Future<bool> zhidieConfirm(BuildContext context, {required String title,
    required String text, required String action}) async {
  final ok = await showDialog<bool>(
    context: context,
    barrierColor: zhidieDialogBarrierColor(Colors.black54, context),
    builder: (context) => zhidieDialogBlur(AlertDialog(
      title: Text(title),
      content: SizedBox(width: 400, child: Text(text,
          style: const TextStyle(fontSize: 13.5, height: 1.6))),
      actions: [
        OutlinedButton(onPressed: () => Navigator.of(context).pop(false),
            child: const Text('取消')),
        FilledButton(
          style: ZhidieColors.isDark(context)
              ? FilledButton.styleFrom(
                  foregroundColor: ZhidieColors.darkDanger,
                  backgroundBuilder: zhidieDangerButtonLayer)
              : FilledButton.styleFrom(backgroundColor: ZhidieColors.danger),
          onPressed: () => Navigator.of(context).pop(true),
          child: Text(action)),
      ],
    )),
  );
  return ok == true;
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
        ZhidieCleanupItem('${i['key']}',
            i['key'] == 'bridge' ? '本机桥项目文件' : '${i['label']}',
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

/// Why the cleanup job failed, as the cloud PC or the platform worded it; '' when it gave none.
String zhidieCleanupError(String json) {
  try {
    final error = (jsonDecode(json) as Map<String, dynamic>)['error'];
    final text = error is String ? error.trim() : '';
    return text.length > 120 ? '${text.substring(0, 120)}…' : text;
  } catch (_) {
    return '';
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
    final sub = ZhidieColors.caption(context);
    final text = ZhidieColors.text(context);
    final picked = items.where((i) => selected.contains(i.key)).toList();
    final total = picked.fold<int>(0, (sum, i) => sum + i.bytes);
    final busy = scanning || cleaning;
    final hasResults = scannedAt != null || items.isNotEmpty;
    Widget row(ZhidieCleanupItem item) => Padding(
          padding: const EdgeInsets.only(left: 16),
          child: Row(children: [
            Checkbox(
              value: selected.contains(item.key),
              onChanged: busy || scannedAt == null || item.skipped || item.count == 0 || onToggle == null
                  ? null : (_) => onToggle!(item.key)),
            const SizedBox(width: 4),
            SizedBox(width: 176, child: Text(item.label, style: TextStyle(
                fontSize: 13, color: item.count == 0 || item.skipped ? sub : text))),
            SizedBox(width: 150, child: Text(item.skipped ? '自动跳过'
                : item.count == 0 ? '无内容' : '${item.count} 项 · ${zhidieSize(item.bytes)}',
                style: TextStyle(fontSize: 13, color: sub))),
            Expanded(child: _doneOrNote(context, item, done[item.key])),
          ]),
        );
    return _card(context,
      icon: Icons.cleaning_services_outlined, title: title,
      subtitle: subtitle,
      trailing: FilledButton.icon(onPressed: busy ? null : onScan,
          icon: const Icon(Icons.radar_rounded, size: 16),
          label: Text(scanning ? '正在扫描…' : hasResults ? '重新扫描' : '扫描')),
      children: [
        if (!hasResults)
          Padding(padding: const EdgeInsets.only(left: 26),
            child: Text('扫描会在云电脑上读取文件内容、计算摘要，并统计数量和大小，不会删除文件。',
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
          Divider(height: 20, indent: 26, color: ZhidieColors.isDark(context)
              ? ZhidieColors.darkDivider : text.withOpacity(.10)),
          Padding(
            padding: const EdgeInsets.only(left: 26),
            child: scannedAt == null ? Text('如需继续清理，请重新扫描。',
                style: TextStyle(fontSize: 13, height: 1.5, color: text)) : Row(children: [
              Expanded(child: Text('默认一项都不勾。删除后无法恢复。被占用而无法删除的文件会跳过，并报告未删除的数量。',
                  style: TextStyle(fontSize: 13, height: 1.5, color: text))),
              if (onSelectAll != null) ...[
                TextButton(onPressed: busy ? null : onSelectAll,
                    child: Text(allSelected ? '取消全选' : '全选')),
                const SizedBox(width: 8),
              ],
              OutlinedButton(
                onPressed: picked.isEmpty || busy ? null : onClean,
                style: OutlinedButton.styleFrom(foregroundColor: ZhidieColors.dangerText(context)),
                child: Text(cleaning ? '正在清理…' : picked.isEmpty ? '先勾选要清理的类别'
                    : '清理所选（${picked.length} 类，${zhidieSize(total)}）')),
            ]),
          ),
        ],
        if (error.isNotEmpty)
          Padding(padding: const EdgeInsets.only(left: 26, top: 4),
            child: SelectableText(error, style: TextStyle(
                fontSize: 13, color: ZhidieColors.dangerText(context)))),
      ],
    );
  }

  Widget _doneOrNote(BuildContext context, ZhidieCleanupItem item,
      ZhidieCleanupDone? result) {
    final style = TextStyle(fontSize: 12, color: ZhidieColors.caption(context));
    if (result != null) {
      final parts = [
        if (result.removed > 0) '已删 ${result.removed} 项',
        if (result.failed > 0) '${result.failed} 项未删掉',
        if (result.note.isNotEmpty) result.note,
      ];
      return Text(parts.isEmpty ? '没有可删的' : parts.join('，'),
          maxLines: 2, overflow: TextOverflow.ellipsis,
          style: style.copyWith(color: result.failed > 0
              ? ZhidieColors.warningText(context) : ZhidieColors.positiveText(context)));
    }
    return Text(item.note, maxLines: 2, overflow: TextOverflow.ellipsis, style: style);
  }
}

/// The second click: names what goes and that it can't be undone.
Future<bool> zhidieConfirmCleanup(BuildContext context, String deviceName,
    List<ZhidieCleanupItem> picked, {String? title}) async {
  final total = picked.fold<int>(0, (sum, i) => sum + i.bytes);
  const syncNote = '清理个人文件时会跳过路径含 OneDrive 的目录和目录链接，其他同步目录中的文件可能被删除。';
  final ok = await showDialog<bool>(
    context: context,
    barrierColor: zhidieDialogBarrierColor(Colors.black54, context),
    builder: (context) => zhidieDialogBlur(AlertDialog(
      scrollable: true,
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
              style: TextStyle(fontSize: 13, height: 1.6,
                  color: ZhidieColors.destructive(context))),
          if (picked.any((item) => item.key == 'ssh_keys'))
            Text('SSH 私钥删除后无法恢复；扫描后如有变化需重新扫描。',
                style: TextStyle(fontSize: 13, height: 1.6,
                    color: ZhidieColors.destructive(context))),
          Text('各账号登录和软件设置不会删。$syncNote',
              style: TextStyle(fontSize: 13, height: 1.6,
                  color: ZhidieColors.subText(context))),
        ],
      )),
      actions: [
        OutlinedButton(onPressed: () => Navigator.of(context).pop(false),
            child: const Text('取消')),
        OutlinedButton(
          style: OutlinedButton.styleFrom(foregroundColor: ZhidieColors.destructive(context),
              backgroundBuilder: zhidieDangerButtonLayer),
          onPressed: () => Navigator.of(context).pop(true),
          child: const Text('永久删除')),
      ],
    )),
  );
  return ok == true;
}

class _DeviceSelector<T> extends StatelessWidget {
  final T value;
  final List<(T, IconData?, String)> options;
  final ValueChanged<T>? onPick;
  const _DeviceSelector({Key? key, required this.value, required this.options,
      this.onPick}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    final sub = ZhidieColors.caption(context);
    final dark = ZhidieColors.isDark(context);
    Widget option((T, IconData?, String) o) {
      final (v, icon, label) = o;
      final selected = v == value;
      return InkWell(
        borderRadius: BorderRadius.circular(9),
        onTap: onPick == null ? null : () => onPick!(v),
        child: AnimatedContainer(
          duration: const Duration(milliseconds: 160),
          constraints: const BoxConstraints(maxWidth: 260),
          padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 7),
          decoration: BoxDecoration(
            borderRadius: BorderRadius.circular(9),
            color: selected
                ? (dark ? ZhidieColors.darkSelected : Colors.white.withOpacity(.92)) : null,
            boxShadow: selected ? [BoxShadow(color: dark
                ? ZhidieColors.darkShadow : ZhidieColors.ink.withOpacity(.08), blurRadius: 6,
                offset: const Offset(0, 2))] : null,
          ),
          child: Row(mainAxisSize: MainAxisSize.min, children: [
            if (icon != null) ...[
              Icon(icon, size: 15, color: selected ? ZhidieColors.accent(context) : sub),
              const SizedBox(width: 6),
            ],
            Flexible(child: Text(label, maxLines: 1, overflow: TextOverflow.ellipsis,
                style: TextStyle(fontSize: 13,
                    fontWeight: selected ? FontWeight.w600 : FontWeight.w400,
                    color: selected ? ZhidieColors.text(context) : sub))),
          ]),
        ),
      );
    }
    return Opacity(
      opacity: onPick == null ? .55 : 1,
      child: Container(
        padding: const EdgeInsets.all(3),
        decoration: BoxDecoration(
          borderRadius: BorderRadius.circular(11),
          color: dark ? ZhidieColors.darkInput : ZhidieColors.text(context).withOpacity(.06),
        ),
        child: Wrap(spacing: 2, runSpacing: 2,
            children: [for (final o in options) option(o)]),
      ),
    );
  }
}

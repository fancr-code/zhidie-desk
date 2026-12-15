import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';

import 'zhidie_clipboard.dart';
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

class ZhidieKeyFile {
  final int id, bytes;
  final String name, path;
  const ZhidieKeyFile(this.id, this.name, this.path, this.bytes);

  static List<ZhidieKeyFile> parse(Map row) => [
    for (final f in (row['files'] as List? ?? const []).whereType<Map>())
      if (f['id'] is int && f['name'] is String && f['path'] is String)
        ZhidieKeyFile(f['id'], f['name'], f['path'], (f['bytes'] as num?)?.toInt() ?? 0),
  ];
}

class ZhidieCredentialItem {
  final String key, title, detail, path, codexConfig;
  final List<ZhidieKeyFile> files;
  final bool present;
  final String result; // '', 'removed', or the failure label (reason in detail)
  bool get failed => result.isNotEmpty && result != 'removed' && result != 'selected';
  const ZhidieCredentialItem(this.key, this.title, this.detail,
      {this.present = false, this.result = '', this.path = '', this.codexConfig = '', this.files = const []});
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
  final String Function(String key)? onOpen;
  final String Function()? openResult;
  final Set<int> selectedFiles;
  final ValueChanged<int>? onFile;
  final List<(DateTime, String, Duration)> supportVisits;

  const ZhidiePrivacyView({Key? key, required this.devices,
      required this.deviceId, required this.onDevice, this.leaseEnds,
      required this.credentials,
      this.scannedAt, this.scanning = false, this.clearing = false,
      this.canClear = true,
      this.credentialError = '', this.visitsStatus = '', required this.onScan,
      required this.onClearAll, required this.onClear,
      required this.supportVisits, this.onRetryVisits, this.cleanup,
      this.onOpen, this.openResult, this.selectedFiles = const {}, this.onFile}) : super(key: key);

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
                child: Column(children: [
                 Row(children: [
                  Icon(_credentialIcon(c.key), size: 18,
                      color: c.present ? ZhidieColors.accent(context) : sub),
                  const SizedBox(width: 8),
                  SizedBox(width: 176, child: Text(zhidieCredentialTitle(c.key, c.title),
                      maxLines: 1, overflow: TextOverflow.ellipsis,
                      style: TextStyle(fontSize: 13, color: c.present ? text : sub))),
                  Expanded(child: Text(c.failed ? '' : c.detail, maxLines: 2,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(fontSize: 13, color: sub))),
                  Align(alignment: Alignment.centerRight,
                    child: c.result == 'selected' ? _chip('已清除所选', positive)
                        : c.result == 'removed' ? _chip('已清除', positive)
                        : c.failed ? _chip(c.result, danger)
                        : c.present ? TextButton(onPressed: !canClear || scanning || clearing ? null : () => onClear(c),
                            style: TextButton.styleFrom(foregroundColor: danger),
                            child: Text(c.key == 'ssh_keys' && selectedFiles.isNotEmpty
                                ? '清除已选（${selectedFiles.length}）' : '清除'))
                        : Text('未发现', style: TextStyle(fontSize: 12, color: sub))),
                 ]),
                 if (c.path.isNotEmpty)
                   _Location(path: c.path, category: c.key == 'bridge' ? 'claude_json' : c.key,
                       onOpen: onOpen, result: openResult,
                       disabled: scanning || clearing, files: c.files, selected: selectedFiles,
                       onFile: canClear ? onFile : null),
                 if (c.key == 'bridge' && c.codexConfig.isNotEmpty)
                   _Location(path: c.codexConfig, category: 'codex', onOpen: onOpen, result: openResult,
                       disabled: scanning || clearing, files: const [], selected: const {}),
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
                  onPressed: !canClear || present.isEmpty || scanning || clearing || selectedFiles.isNotEmpty
                      ? null : onClearAll,
                  style: OutlinedButton.styleFrom(foregroundColor: danger),
                  child: Text(!canClear ? '请重新扫描' : present.isNotEmpty ? '全部清除（${present.length} 类密钥）'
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
      scrollable: true,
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
  final String key, label, note, path, impact;
  final List<ZhidieKeyFile> files;
  final int count, bytes;
  final bool manual;
  final bool? present;
  final bool skipped; // e.g. redirected to OneDrive: never deleted
  const ZhidieCleanupItem(this.key, this.label,
      {this.count = 0, this.bytes = 0, this.note = '', this.skipped = false,
       this.path = '', this.impact = '', this.manual = false, this.present, this.files = const []});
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
            path: '${i['path'] ?? ''}', present: i['present'] as bool?,
            impact: '${i['impact'] ?? ''}', manual: i['manual'] == true,
            files: ZhidieKeyFile.parse(i),
            note: '${i['note'] ?? ''}'.replaceAll('应用数据（.t3）', '编程工作台数据')
                .replaceAll('应用数据（rustdesk）', '被控端数据'),
            skipped: i['skipped'] == true),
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

class _Location extends StatefulWidget {
  final String path, category;
  final bool disabled;
  final String Function(String key)? onOpen;
  final String Function()? result;
  final List<ZhidieKeyFile> files;
  final Set<int> selected;
  final ValueChanged<int>? onFile;
  const _Location({required this.path, required this.category, required this.disabled,
      this.onOpen, this.result, required this.files, required this.selected, this.onFile});

  @override
  State<_Location> createState() => _LocationState();
}

class _LocationState extends State<_Location> {
  Timer? _poll;
  String _error = '';

  @override
  void dispose() {
    _poll?.cancel();
    super.dispose();
  }

  void _open() {
    final error = widget.onOpen!(widget.category);
    setState(() => _error = error);
    if (error.isNotEmpty || widget.result == null) return;
    _poll = Timer.periodic(const Duration(seconds: 1), (timer) {
      final json = widget.result!();
      final (state, _, _) = zhidieParseCleanupResult(json);
      if (state == 'running') return;
      timer.cancel();
      setState(() {
        _poll = null;
        if (state != 'done') {
          final reason = zhidieCleanupError(json);
          _error = reason.isEmpty ? '打不开，请复制路径到云电脑上查看。' : reason;
        }
      });
    });
  }

  @override
  Widget build(BuildContext context) {
    final sub = ZhidieColors.caption(context);
    return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      Row(children: [
        Expanded(child: SelectableText(widget.path, style: _mono.copyWith(color: sub))),
        if (widget.path.isNotEmpty)
          IconButton(tooltip: '复制路径', icon: const Icon(Icons.copy_outlined, size: 16),
              onPressed: () => zhidieCopyText(context, widget.path, '已复制路径')),
        TextButton.icon(
            onPressed: _poll != null || widget.disabled || widget.onOpen == null
                ? null : _open,
            icon: const Icon(Icons.folder_open_outlined, size: 17),
            label: Text(_poll != null ? '正在打开…' : switch (widget.category) {
              'recycle' => '打开回收站',
              'clipboard' => '打开剪贴板设置',
              'git_credentials' => '打开凭据管理器',
              'api_keys' => '打开环境变量',
              _ => '打开文件夹',
            })),
      ]),
      if (_error.isNotEmpty)
        Text(_error, style: TextStyle(fontSize: 13, color: ZhidieColors.dangerText(context))),
      if (widget.category == 'ssh_keys' && widget.files.isNotEmpty)
        ExpansionTile(
          tilePadding: EdgeInsets.zero,
          title: Text('选择私钥文件（已选 ${widget.selected.length} / ${widget.files.length}）',
              style: const TextStyle(fontSize: 13)),
          subtitle: Text(widget.selected.isEmpty ? '未勾选文件时，点清除会确认删除整类私钥。' : '只清除勾选的私钥。'),
          children: [
            for (final f in widget.files)
              CheckboxListTile(
                  controlAffinity: ListTileControlAffinity.leading,
                  value: widget.selected.contains(f.id),
                  onChanged: widget.disabled || widget.onFile == null ? null : (_) => widget.onFile!(f.id),
                  title: Text(f.name), subtitle: Text(f.path, style: _mono)),
          ]),
    ]);
  }
}

class ZhidieCleanupView extends StatelessWidget {
  final List<ZhidieCleanupItem> items;
  final Set<String> selected;
  final Map<String, ZhidieCleanupDone> done;
  final DateTime? scannedAt;
  final bool scanning, cleaning;
  final String error;
  final VoidCallback? onScan, onClean;
  final ValueChanged<String>? onToggle;
  final ValueChanged<ZhidieCleanupItem>? onClear;
  final String Function(String key)? onOpen;
  final String Function()? openResult;
  final Set<int> selectedFiles;
  final ValueChanged<int>? onFile;
  final String title, subtitle;
  /// Shown as 「全选」/「取消全选」 next to the clean button when set.
  final VoidCallback? onSelectAll;
  final bool allSelected;
  /// Headed sections by category key, in order; keys in no section are
  /// listed last for individual confirmation. Null lists every item flat.
  final List<(String, List<String>)>? groups;
  const ZhidieCleanupView({Key? key, required this.items,
      required this.selected, this.done = const {}, this.scannedAt,
      this.scanning = false, this.cleaning = false, this.error = '',
      this.onScan, this.onClean, this.onToggle, this.onClear, this.onOpen, this.openResult,
      this.selectedFiles = const {}, this.onFile,
      this.title = '清理个人数据',
      this.subtitle = '批量清理保留软件登录。登录和设置只能逐项确认清除。',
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
    if (rest.isNotEmpty) out.add(('仅可逐项清除', rest));
    return out;
  }

  @override
  Widget build(BuildContext context) {
    final sub = ZhidieColors.caption(context);
    final text = ZhidieColors.text(context);
    final picked = items.where((i) => !i.manual && selected.contains(i.key)).toList();
    final total = picked.fold<int>(0, (sum, i) => sum + i.bytes);
    final busy = scanning || cleaning;
    final hasResults = scannedAt != null || items.isNotEmpty;
    Widget row(ZhidieCleanupItem item) {
      final disabled = busy || scannedAt == null || item.skipped || item.count == 0;
      final partial = item.key == 'ssh_keys' && selectedFiles.isNotEmpty;
      final summary = item.count > 0 ? '${item.count} 项 · ${zhidieSize(item.bytes)}'
          : item.present == false ? '没有' : item.skipped ? '已跳过'
          : item.present == true ? '有 · 0 项' : '没有';
      return Container(
        key: ValueKey(item.key),
        margin: const EdgeInsets.only(left: 16),
        padding: const EdgeInsets.symmetric(vertical: 4),
        decoration: BoxDecoration(border: Border(bottom: BorderSide(
            color: ZhidieColors.isDark(context) ? ZhidieColors.darkDivider : text.withOpacity(.10)))),
        child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Row(children: [
            if (!item.manual)
              Checkbox(value: selected.contains(item.key),
                  onChanged: disabled || partial || onToggle == null ? null : (_) => onToggle!(item.key))
            else
              Padding(padding: const EdgeInsets.symmetric(horizontal: 10),
                  child: Icon(Icons.lock_outline, size: 18, color: sub)),
            Expanded(child: Text(item.label, style: TextStyle(
                fontSize: 13, fontWeight: FontWeight.w600, color: item.count == 0 ? sub : text))),
            const SizedBox(width: 6),
            Text(done.containsKey(item.key) ? '扫描时 $summary' : summary,
                style: TextStyle(fontSize: 13, color: sub)),
            const SizedBox(width: 6),
            TextButton(onPressed: disabled || onClear == null ? null : () => onClear!(item),
                style: TextButton.styleFrom(foregroundColor: ZhidieColors.dangerText(context)),
                child: Text(partial ? '清除已选（${selectedFiles.length}）' : '清除')),
          ]),
          Padding(padding: const EdgeInsets.only(left: 38), child: Column(
            crossAxisAlignment: CrossAxisAlignment.start, children: [
              if (done.containsKey(item.key) || !partial && item.note.isNotEmpty)
                _doneOrNote(context, item, done[item.key]),
              _Location(path: item.path, category: item.key, onOpen: onOpen, result: openResult,
                  disabled: busy, files: scannedAt == null ? const [] : item.files, selected: selectedFiles,
                  onFile: disabled ? null : onFile),
            ])),
        ]));
    }
    return _card(context,
      icon: Icons.cleaning_services_outlined, title: title,
      subtitle: subtitle,
      trailing: FilledButton.icon(onPressed: busy ? null : onScan,
          icon: const Icon(Icons.radar_rounded, size: 16),
          label: Text(scanning ? '正在扫描…' : hasResults ? '重新扫描' : '扫描')),
      children: [
        if (!hasResults)
          Padding(padding: const EdgeInsets.only(left: 26),
            child: Text('扫描个人文件时会在云电脑上读取文件内容、计算摘要。登录和设置只统计位置、数量和大小。'
                '扫描 SSH 私钥时会在云电脑上读取文件头，可展开查看文件名和路径。扫描不会删除文件或上传文件内容。',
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
    return Text(item.note, style: style);
  }
}

/// The second click: names what goes and that it can't be undone.
Future<bool> zhidieConfirmCleanup(BuildContext context, String deviceName,
    List<ZhidieCleanupItem> picked, {String? title, List<ZhidieKeyFile> files = const []}) async {
  if (picked.isEmpty || (picked.length > 1 && picked.any((item) => item.manual))) return false;
  final total = files.isEmpty ? picked.fold<int>(0, (sum, i) => sum + i.bytes)
      : files.fold<int>(0, (sum, f) => sum + f.bytes);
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
          if (files.isNotEmpty)
            for (final f in files) Text(f.path, style: _mono)
          else for (final item in picked)
            Padding(padding: const EdgeInsets.only(bottom: 4), child: Text(
                '· ${item.label}：${item.count} 项，${zhidieSize(item.bytes)}',
                style: const TextStyle(fontSize: 13.5))),
          const SizedBox(height: 8),
          const Text('这会影响这台云电脑上共用当前 Windows 账号的所有人。'),
          Text('共 ${zhidieSize(total)}，删除后无法恢复。',
              style: TextStyle(fontSize: 13, height: 1.6,
                  color: ZhidieColors.destructive(context))),
          if (picked.any((item) => item.key == 'ssh_keys'))
            Text('SSH 私钥删除后无法恢复；扫描后如有变化需重新扫描。使用这些私钥的连接需要重新配置。',
                style: TextStyle(fontSize: 13, height: 1.6,
                    color: ZhidieColors.destructive(context))),
          Text(picked.first.manual ? picked.first.impact : '各账号登录和软件设置不会删。$syncNote',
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

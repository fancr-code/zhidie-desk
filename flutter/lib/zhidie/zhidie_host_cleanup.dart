import 'dart:async';

import 'package:flutter/material.dart';
import 'package:get/get.dart';

import '../desktop/widgets/tabbar_widget.dart';
import 'zhidie_glass.dart';
import 'zhidie_privacy.dart';
import 'zhidie_theme.dart';

const _kTab = '清除用户数据';
const _kNote = '可删除个人文件、使用痕迹、旧版智能体数据和本机桥项目文件，也可清除 SSH 私钥。各软件的登录都保留。';
const kZhidieHostCleanupSubtitle = '退租和换客户时不会自动删除任何东西，删除前都要有人确认。'
    '先扫描，看清每一类要删什么，确认后才执行。可单独清除 SSH 私钥，各软件的登录都保留。';
// Category keys from the host cleanup job; unknown keys land under 「其他」.
const kZhidieHostCleanupGroups = [
  ('个人文件', ['desktop', 'documents', 'downloads', 'pictures', 'videos', 'music', 'recycle']),
  ('使用痕迹', ['temp', 'recent', 'clipboard', 'browser_edge', 'browser_chrome']),
  ('旧版智能体数据和本机桥项目文件', ['t3_data', 'bridge']),
  ('密钥', ['ssh_keys']),
];

/// The host-side cleanup job; each call returns '' or the error, [result] the
/// same JSON as mainZhidieCleanupResult.
class ZhidieHostCleanupApi {
  final String Function() scan;
  final String Function(List<String> keys) run;
  final String Function() result;
  const ZhidieHostCleanupApi(
      {required this.scan, required this.run, required this.result});
}

/// The host window is too narrow for the list, so it opens in its own tab,
/// which the incoming-only window gives the settings size.
void zhidieOpenHostCleanup(ZhidieHostCleanupApi api) {
  try {
    Get.find<DesktopTabController>().add(TabInfo(
        key: _kTab,
        label: _kTab,
        selectedIcon: Icons.cleaning_services,
        unselectedIcon: Icons.cleaning_services_outlined,
        page: ZhidieHostCleanupPage(key: const ValueKey(_kTab), api: api)));
  } catch (e) {
    debugPrintStack(label: '$e');
  }
}

class ZhidieHostCleanupCard extends StatelessWidget {
  final VoidCallback onOpen;
  const ZhidieHostCleanupCard({Key? key, required this.onOpen}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    return Padding(
      padding: const EdgeInsets.only(top: 12),
      child: ZhidieFrost(radius: 16, child: Padding(
        padding: const EdgeInsets.all(16),
        child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          Row(children: [
            Icon(Icons.cleaning_services_outlined, size: 18,
                color: ZhidieColors.accent(context)),
            const SizedBox(width: 8),
            Text(_kTab, style: Theme.of(context).textTheme.titleSmall),
          ]),
          const SizedBox(height: 8),
          Text(_kNote,
              style: Theme.of(context).textTheme.bodySmall),
          const SizedBox(height: 10),
          OutlinedButton(onPressed: onOpen, child: const Text('查看并清理')),
        ]),
      )),
    );
  }
}

class ZhidieHostCleanupPage extends StatefulWidget {
  final ZhidieHostCleanupApi api;
  final String? deviceName;
  const ZhidieHostCleanupPage({Key? key, required this.api, this.deviceName}) : super(key: key);

  @override
  State<ZhidieHostCleanupPage> createState() => _ZhidieHostCleanupPageState();
}

class _ZhidieHostCleanupPageState extends State<ZhidieHostCleanupPage> {
  var _items = <ZhidieCleanupItem>[];
  var _done = <String, ZhidieCleanupDone>{};
  final _selected = <String>{};
  DateTime? _scannedAt;
  var _scanning = false, _cleaning = false;
  var _error = '';
  Timer? _poll;

  @override
  void dispose() {
    _poll?.cancel();
    super.dispose();
  }

  bool _eligible(ZhidieCleanupItem i) => !i.skipped && i.count > 0;

  List<String> get _everything => [for (final i in _items) if (_eligible(i)) i.key];

  void _start(bool cleaning, String Function() call) {
    final error = call();
    setState(() {
      _error = error;
      if (error.isNotEmpty) return;
      _scanning = !cleaning;
      _cleaning = cleaning;
      _done = {};
      if (!cleaning) {
        _items = [];
        _selected.clear();
        _scannedAt = null;
      }
    });
    if (error.isEmpty) {
      _poll?.cancel();
      _poll = Timer.periodic(const Duration(seconds: 1), (_) => _check());
    }
  }

  void _check() {
    final result = widget.api.result();
    final (state, items, done) = zhidieParseCleanupResult(result);
    if (state == 'running') return;
    _poll?.cancel();
    if (!mounted) return;
    setState(() {
      if (state != 'done') {
        // Say why when the cloud PC told us: 「请重试」 alone leaves nothing to act on.
        final reason = zhidieCleanupError(result);
        _error = reason.isNotEmpty
            ? '${_scanning ? '扫描失败' : '清理未完成'}：$reason'
            : _scanning ? '扫描失败，请重试' : '部分未清理，请看列表或重试';
      }
      if (_scanning) {
        _items = state == 'done'
            ? items : [];
        if (widget.deviceName != null) {
          _items.removeWhere((item) => item.key == 'ssh_keys');
        }
        _scannedAt = DateTime.now();
      } else {
        _done = done;
        _scannedAt = null;
        _selected.clear();
      }
      _scanning = _cleaning = false;
    });
  }

  Future<void> _clean() async {
    final picked = _items.where((i) => _selected.contains(i.key)).toList();
    if (picked.isEmpty || _scannedAt == null) return;
    final scannedAt = _scannedAt;
    final ok = await zhidieConfirmCleanup(context, widget.deviceName ?? '这台云电脑', picked,
        title: widget.deviceName == null ? '清除这台云电脑上的这些用户数据？' : null);
    if (!ok || !mounted || _scannedAt != scannedAt || _scanning || _cleaning) return;
    final keys = [for (final i in picked) i.key];
    _start(true, () => widget.api.run(keys));
  }

  @override
  Widget build(BuildContext context) {
    final host = widget.deviceName == null;
    final view = ZhidieCleanupView(
        title: host ? _kTab : '清理个人数据',
        subtitle: host ? kZhidieHostCleanupSubtitle : '清除选中的个人文件和使用痕迹。各软件的登录和密钥都保留。',
        groups: host ? kZhidieHostCleanupGroups : null,
        items: _items,
        selected: _selected,
        done: _done,
        scannedAt: _scannedAt,
        scanning: _scanning,
        cleaning: _cleaning,
        error: _error,
        onScan: () => _start(false, widget.api.scan),
        onClean: _clean,
        onToggle: (k) => setState(
            () => _selected.contains(k) ? _selected.remove(k) : _selected.add(k)),
        allSelected: _everything.isNotEmpty && _everything.every(_selected.contains),
        onSelectAll: () => setState(() {
          final all = _everything;
          all.every(_selected.contains) ? _selected.removeAll(all) : _selected.addAll(all);
        }),
    );
    return host ? ZhidieBackdrop(child: SingleChildScrollView(
      padding: const EdgeInsets.all(20), child: view,
    )) : view;
  }
}

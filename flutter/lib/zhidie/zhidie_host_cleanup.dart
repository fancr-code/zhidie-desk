import 'dart:async';

import 'package:flutter/material.dart';
import 'package:get/get.dart';

import '../desktop/widgets/tabbar_widget.dart';
import 'zhidie_glass.dart';
import 'zhidie_privacy.dart';
import 'zhidie_theme.dart';

const _kTab = '清除用户数据';
const _kNote = '删文件和使用痕迹，可选退出 T3 Code 官方登录；微信、浏览器、Claude 等其他登录都保留。';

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
  const ZhidieHostCleanupPage({Key? key, required this.api}) : super(key: key);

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

  void _start(bool cleaning, String Function() call) {
    final error = call();
    setState(() {
      _error = error;
      if (error.isNotEmpty) return;
      _scanning = !cleaning;
      _cleaning = cleaning;
    });
    if (error.isEmpty) {
      _poll?.cancel();
      _poll = Timer.periodic(const Duration(seconds: 1), (_) => _check());
    }
  }

  void _check() {
    final (state, items, done) = zhidieParseCleanupResult(widget.api.result());
    if (state == 'running') return;
    _poll?.cancel();
    if (!mounted) return;
    setState(() {
      if (state == 'failed') {
        _error = _scanning ? '扫描失败，请重试' : '部分未清理，请看列表或重试';
      }
      if (items.isNotEmpty) _items = items;
      if (_scanning) {
        _scannedAt = DateTime.now();
        _done = {};
        _selected.removeWhere((k) => !_items.any((i) => i.key == k && _eligible(i)));
      } else {
        _done = done;
        _selected.clear();
      }
      _scanning = _cleaning = false;
    });
  }

  Future<void> _clean() async {
    final picked = _items.where((i) => _selected.contains(i.key)).toList();
    if (picked.isEmpty) return;
    final ok = await zhidieConfirmCleanup(context, '这台云电脑', picked,
        title: '清除这台云电脑上的这些用户数据？');
    if (!ok || !mounted) return;
    final keys = [for (final i in picked) i.key];
    _start(true, () => widget.api.run(keys));
  }

  @override
  Widget build(BuildContext context) {
    return ZhidieBackdrop(child: SingleChildScrollView(
      padding: const EdgeInsets.all(20),
      child: ZhidieCleanupView(
        title: _kTab,
        subtitle: _kNote,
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
        allSelected: _items.any(_eligible) &&
            _items.where(_eligible).every((i) => _selected.contains(i.key)),
        onSelectAll: () => setState(() {
          final all = [for (final i in _items) if (_eligible(i)) i.key];
          all.every(_selected.contains) ? _selected.clear() : _selected.addAll(all);
        }),
      ),
    ));
  }
}

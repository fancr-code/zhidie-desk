import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:url_launcher/url_launcher.dart';

import '../common.dart' show showToast;
import '../models/platform_model.dart';
import 'zhidie_host_cleanup.dart';
import 'zhidie_privacy.dart';

class ZhidiePrivacyPanel extends StatefulWidget {
  final List<(String, String)> devices;

  const ZhidiePrivacyPanel({super.key, required this.devices});

  @override
  State<ZhidiePrivacyPanel> createState() => _ZhidiePrivacyPanelState();
}

class _ZhidiePrivacyPanelState extends State<ZhidiePrivacyPanel> {
  String? _selected;

  @override
  Widget build(BuildContext context) {
    if (widget.devices.isEmpty) {
      return const Text('密钥与隐私需要一台租期内的 Windows 云电脑。');
    }
    final (id, name) = widget.devices.firstWhere((device) => device.$1 == _selected,
        orElse: () => widget.devices.first);
    return _DevicePrivacy(key: ValueKey(id), id: id, name: name,
        devices: widget.devices, onPick: (value) => setState(() => _selected = value));
  }
}

class _DevicePrivacy extends StatefulWidget {
  final String id, name;
  final List<(String, String)> devices;
  final ValueChanged<String> onPick;

  const _DevicePrivacy({super.key, required this.id, required this.name,
      required this.devices, required this.onPick});

  @override
  State<_DevicePrivacy> createState() => _DevicePrivacyState();
}

class _DevicePrivacyState extends State<_DevicePrivacy> {
  final _credentials = <String, ZhidieCredentialItem>{};
  List<(DateTime, String, Duration)> _visits = [];
  DateTime? _leaseEnds, _scannedAt;
  var _visitsStatus = '正在读取访问记录…', _error = '';
  var _scanning = false, _clearing = false, _canClear = false;
  Timer? _poll;

  @override
  void initState() {
    super.initState();
    unawaited(_loadVisits());
  }

  @override
  void dispose() {
    _poll?.cancel();
    super.dispose();
  }

  Future<void> _loadVisits() async {
    try {
      final data = jsonDecode(await bind.mainZhidiePrivacyLog(id: widget.id)) as Map;
      final entries = data['entries'] as List;
      final visits = <(DateTime, String, Duration)>[];
      for (final entry in entries.whereType<Map>()) {
        if (entry['kind'] != 'staff' && entry['kind'] != 'link') continue;
        final start = entry['start_ms'] as int;
        final end = (entry['end_ms'] as int?) ?? DateTime.now().millisecondsSinceEpoch;
        visits.add((DateTime.fromMillisecondsSinceEpoch(start), '${entry['who']}',
            Duration(milliseconds: end >= start ? end - start : 0)));
      }
      if (!mounted) return;
      setState(() {
        _visits = visits;
        _visitsStatus = '';
        final end = data['lease_end_ms'] as int?;
        _leaseEnds = end == null ? null : DateTime.fromMillisecondsSinceEpoch(end);
      });
    } catch (_) {
      if (mounted) setState(() => _visitsStatus = '暂时无法读取访问记录');
    }
  }

  void _start({List<String>? keys}) {
    final error = keys == null ? bind.mainZhidiePrivacyScan(id: widget.id)
        : bind.mainZhidiePrivacyClear(id: widget.id, keysJson: jsonEncode(keys));
    setState(() {
      _error = error;
      if (error.isNotEmpty) return;
      _scanning = keys == null;
      _clearing = keys != null;
      _canClear = false;
      if (_scanning) {
        _credentials.clear();
        _scannedAt = null;
      }
    });
    if (error.isNotEmpty) return;
    _poll?.cancel();
    _poll = Timer.periodic(const Duration(seconds: 1), (_) => _readKeys());
  }

  void _readKeys() {
    final data = jsonDecode(bind.mainZhidiePrivacyResult(id: widget.id)) as Map;
    if (data['state'] == 'running') return;
    _poll?.cancel();
    final rows = (data['items'] as List? ?? const []).whereType<Map>();
    final removed = (data['removed'] as List? ?? const []).whereType<String>().toSet();
    final failed = {for (final row in (data['failed'] as List? ?? const []).whereType<Map>())
      '${row['key']}': '${row['message']}'};
    setState(() {
      for (final row in rows) {
        final key = '${row['key']}';
        if (!kZhidieKeyItems.contains(key)) continue;
        _credentials[key] = ZhidieCredentialItem(key, '${row['label']}', '${row['detail']}',
            present: row['present'] == true,
            result: failed[key] ?? (removed.contains(key) ? 'removed' : ''));
      }
      if (data['state'] != 'done') {
        _error = failed.values.firstOrNull ?? '密钥操作未完成，请重新扫描';
        _credentials.clear();
      }
      _scannedAt = _credentials.isEmpty ? null : DateTime.now();
      _canClear = _scanning && data['state'] == 'done';
      _scanning = _clearing = false;
    });
  }

  Future<void> _clear(List<ZhidieCredentialItem> items) async {
    if (items.isEmpty || !_canClear || _scanning || _clearing) return;
    final scan = _scannedAt;
    final labels = items.map((item) =>
        '• ${zhidieCredentialTitle(item.key, item.title)} ${item.detail}').join('\n');
    final ok = await zhidieConfirm(context, title: '清除「${widget.name}」上的密钥？',
        text: '$labels\n\n清除后无法恢复。各软件的登录都会保留。', action: '确认清除');
    if (ok && mounted && scan == _scannedAt && !_scanning && !_clearing) {
      _start(keys: items.map((item) => item.key).toList());
    }
  }

  void _manageToken() {
    showDialog<void>(context: context, builder: (context) => AlertDialog(
      title: const Text('管理本机桥令牌'),
      content: SizedBox(width: 480,
        child: ZhidieBridgeTokenPanel(deviceId: widget.id, onError: showToast)),
      actions: [TextButton(onPressed: () => Navigator.of(context).pop(), child: const Text('关闭'))],
    )).then((_) { if (mounted) setState(() {}); });
  }

  @override
  Widget build(BuildContext context) => ZhidiePrivacyView(
      devices: widget.devices, deviceId: widget.id, onDevice: widget.onPick,
      leaseEnds: _leaseEnds, supportVisits: _visits, visitsStatus: _visitsStatus,
      token: zhidieBridgeTokenFor(widget.id) ?? const ZhidieBridgeToken(),
      onManageToken: _manageToken,
      onCloseAllBridges: () async {
        final error = await zhidieStopAllBridges(context);
        if (!mounted || error == null) return;
        if (error.isNotEmpty) showToast(error);
        setState(() {});
      },
      credentials: _credentials.values.toList(), scannedAt: _scannedAt,
      scanning: _scanning, clearing: _clearing, canClear: _canClear, credentialError: _error,
      onScan: () => _start(), onClear: (item) => _clear([item]),
      onClearAll: () => _clear(_credentials.values.where((item) => item.present).toList()),
      onOpenUrl: (url) => launchUrl(Uri.parse(url), mode: LaunchMode.externalApplication),
      cleanup: ZhidieHostCleanupPage(deviceName: widget.name, api: ZhidieHostCleanupApi(
        scan: () => bind.mainZhidieCleanupScan(id: widget.id),
        run: (keys) => bind.mainZhidieCleanupRun(id: widget.id, keysJson: jsonEncode(keys)),
        result: () => bind.mainZhidieCleanupResult(id: widget.id),
      )),
  );
}

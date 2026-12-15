import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';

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
      _selected = null;
      return const Text('密钥与隐私需要一台租期内的 Windows 云电脑。');
    }
    final (id, name) = widget.devices.firstWhere((device) => device.$1 == _selected,
        orElse: () => widget.devices.first);
    _selected = id;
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
  final _files = <int>{};
  String? _scanId;
  List<(DateTime, String, Duration)> _visits = [];
  DateTime? _leaseEnds, _scannedAt;
  static const _visitsError = '暂时无法读取访问记录';
  var _visitsStatus = '', _error = '';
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
    setState(() => _visitsStatus = '正在读取访问记录…');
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
      if (mounted) setState(() => _visitsStatus = _visitsError);
    }
  }

  void _start({Object? keys}) {
    final error = keys == null ? bind.mainZhidiePrivacyScan(id: widget.id)
        : bind.mainZhidiePrivacyClear(id: widget.id, keysJson: jsonEncode(keys));
    setState(() {
      _error = error.isEmpty ? '' : '${keys == null ? '扫描失败' : '清除失败'}：$error';
      if (error.isNotEmpty) return;
      _scanning = keys == null;
      _clearing = keys != null;
      _canClear = false;
      _files.clear();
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
    final failureLabel = _scanning ? '扫描失败' : '清除失败';
    setState(() {
      for (final row in rows) {
        final key = '${row['key']}';
        if (!kZhidieKeyItems.contains(key)) continue;
        final failure = failed[key];
        _credentials[key] = ZhidieCredentialItem(key, '${row['label']}', failure ?? '${row['detail']}',
            present: row['present'] == true,
            path: '${row['path'] ?? ''}', codexConfig: '${row['codex_config'] ?? ''}',
            files: ZhidieKeyFile.parse(row),
            result: failure != null ? failureLabel
                : removed.contains(key) ? (data['action'] == 'privacy-ssh-clear' ? 'selected' : 'removed') : '');
      }
      if (data['state'] != 'done') {
        _error = '$failureLabel：${failed.values.firstOrNull ?? '请重新扫描'}';
        _credentials.clear();
      }
      _scannedAt = _credentials.isEmpty ? null : DateTime.now();
      _canClear = _scanning && data['state'] == 'done';
      _scanId = _canClear ? data['scan_id'] as String? : null;
      _scanning = _clearing = false;
    });
  }

  Future<void> _clear(List<ZhidieCredentialItem> items) async {
    if (items.isEmpty || !_canClear || _scanning || _clearing) return;
    final scan = _scannedAt;
    final partial = items.length == 1 && items.first.key == 'ssh_keys' && _files.isNotEmpty;
    if (items.length > 1 && _files.isNotEmpty) return;
    final files = items.first.files.where((f) => _files.contains(f.id)).toList();
    if (partial && files.length != _files.length) return;
    final labels = partial ? files.map((file) => file.path).join('\n') : items.map((item) =>
        '• ${zhidieCredentialTitle(item.key, item.title)} ${item.detail}').join('\n');
    final ok = await zhidieConfirm(context, title: '清除「${widget.name}」上的密钥？',
        text: '$labels\n\n清除后无法恢复。共用这台云电脑当前 Windows 账号的人都需要重新配置这些密钥。'
            '各软件的登录都会保留。', action: '确认清除');
    if (ok && mounted && scan == _scannedAt && !_scanning && !_clearing) {
      _start(keys: partial
          ? {'op': 'clear', 'key': 'ssh_keys', 'confirm': true, 'scan_id': _scanId,
              'files': files.map((file) => file.id).toList()..sort()}
          : items.map((item) => item.key).toList());
    }
  }

  String _scanCleanup() {
    final error = bind.mainZhidieCleanupScan(id: widget.id);
    if (error.isEmpty && _scannedAt != null) {
      setState(() {
        _canClear = false;
        _files.clear();
        _credentials.clear();
        _scannedAt = null;
      });
    }
    return error;
  }

  @override
  Widget build(BuildContext context) => ZhidiePrivacyView(
      devices: widget.devices, deviceId: widget.id, onDevice: widget.onPick,
      leaseEnds: _leaseEnds, supportVisits: _visits, visitsStatus: _visitsStatus,
      onRetryVisits: _visitsStatus == _visitsError ? _loadVisits : null,
      credentials: _credentials.values.toList(), scannedAt: _scannedAt,
      scanning: _scanning, clearing: _clearing, canClear: _canClear, credentialError: _error,
      onScan: () => _start(), onClear: (item) => _clear([item]),
      onClearAll: () => _clear(_credentials.values.where((item) => item.present).toList()),
      selectedFiles: _files,
      onFile: (id) => setState(() {
        if (!_files.add(id)) _files.remove(id);
      }),
      onOpen: (key) => bind.mainZhidieCleanupRun(id: widget.id,
          keysJson: jsonEncode({'op': 'open', 'key': key})),
      openResult: () => bind.mainZhidieCleanupResult(id: widget.id),
      // Both cards use the same per-device job. A new key scan invalidates the old cleanup.
      cleanup: ZhidieHostCleanupPage(key: ValueKey(_scanning), deviceName: widget.name, api: ZhidieHostCleanupApi(
        scan: _scanCleanup,
        run: (keys) => bind.mainZhidieCleanupRun(id: widget.id, keysJson: jsonEncode(keys)),
        result: () => bind.mainZhidieCleanupResult(id: widget.id),
      )),
  );
}

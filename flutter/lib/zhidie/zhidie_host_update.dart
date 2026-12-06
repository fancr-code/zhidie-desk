import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';

import 'zhidie_glass.dart';
import 'zhidie_host_update_web.dart'
    if (dart.library.ffi) 'zhidie_host_update_native.dart';

Future<String> _callService(String action) => compute(callHostUpdate, action);

class ZhidieHostUpdateSettings extends StatefulWidget {
  const ZhidieHostUpdateSettings({super.key, this.request = _callService});

  final Future<String> Function(String) request;

  @override
  State<ZhidieHostUpdateSettings> createState() =>
      _ZhidieHostUpdateSettingsState();
}

class _HostUpdateStatus {
  const _HostUpdateStatus({
    this.state = '',
    this.current = '',
    this.target = '',
    this.confirmation = '',
    this.error = '',
  });

  final String state;
  final String current;
  final String target;
  final String confirmation;
  final String error;

  bool get busy => state == 'checking' || state == 'updating';
}

class _ZhidieHostUpdateSettingsState extends State<ZhidieHostUpdateSettings> {
  static const _failed = '检查更新失败，请稍后重试';
  // Estimate for the existing Windows service restart and client reconnect.
  static const _restartSeconds = 30;

  var _status = const _HostUpdateStatus();
  String? _action;
  String _actionError = '';
  Future<_HostUpdateStatus>? _statusRead;
  Timer? _timer;

  @override
  void initState() {
    super.initState();
    unawaited(_refresh());
    _timer = Timer.periodic(const Duration(seconds: 2), (_) => _refresh());
  }

  @override
  void dispose() {
    _timer?.cancel();
    super.dispose();
  }

  Future<_HostUpdateStatus> _readStatus() async {
    try {
      final reply = await widget.request('status');
      if (!reply.startsWith('{')) {
        return _HostUpdateStatus(error: reply.isEmpty ? _failed : reply);
      }
      final data = jsonDecode(reply) as Map<String, dynamic>;
      return _HostUpdateStatus(
        state: data['state'] as String,
        current: '${data['current_version']}，构建 ${data['current_build']}',
        target: '${data['version']}，构建 ${data['build']}',
        confirmation: data['confirmation'] as String? ?? '',
        error: data['error'] as String,
      );
    } catch (_) {
      return const _HostUpdateStatus(error: '无法读取更新状态，请确认知迭服务正在运行');
    }
  }

  Future<void> _refresh() async {
    if (_statusRead != null || _action != null) return;
    final pending = _readStatus();
    _statusRead = pending;
    final status = await pending;
    _statusRead = null;
    if (mounted && _action == null) setState(() => _status = status);
  }

  Future<void> _perform(String action) async {
    if (_action != null || _status.busy) return;
    final confirmation = _status.confirmation;
    setState(() {
      _action = action;
      _actionError = '';
    });
    if (action == 'install') {
      final confirmed = await showDialog<bool>(
        context: context,
        builder: (context) => AlertDialog(
          title: const Text('确认立即更新'),
          content: Text('将安装 ${_status.target}。更新期间远程连接会断开，约 $_restartSeconds 秒后自动恢复。'),
          actions: [
            TextButton(
              onPressed: () => Navigator.of(context).pop(false),
              child: const Text('取消'),
            ),
            FilledButton(
              onPressed: () => Navigator.of(context).pop(true),
              child: const Text('立即更新'),
            ),
          ],
        ),
      );
      if (!mounted) return;
      if (confirmed != true) {
        setState(() => _action = null);
        return;
      }
    }
    await _statusRead;
    if (!mounted) return;
    String error;
    try {
      error = await widget.request(
          action == 'install' ? 'install:$confirmation' : action);
    } catch (_) {
      error = action == 'check' ? _failed : '无法启动更新，请稍后重试';
    }
    if (!mounted) return;
    final status = await _readStatus();
    if (!mounted) return;
    setState(() {
      _action = null;
      _actionError = error;
      _status = status;
    });
  }

  @override
  Widget build(BuildContext context) {
    final checking = _action == 'check' || _status.state == 'checking';
    final updating = _status.state == 'updating';
    final busy = _action != null || _status.busy;
    final available = _status.state == 'available' && _status.confirmation.isNotEmpty;
    final error = _actionError.isEmpty ? _status.error : _actionError;
    return Padding(
      padding: const EdgeInsets.fromLTRB(15, 4, 15, 4),
      child: Align(
        alignment: Alignment.centerLeft,
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 540),
          child: ZhidieFrost(
            radius: 12,
            child: Padding(
              padding: const EdgeInsets.all(18),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  const Text('软件更新',
                      style:
                          TextStyle(fontSize: 15, fontWeight: FontWeight.w600)),
                  const SizedBox(height: 12),
                  Row(
                    children: [
                      Expanded(
                        child: Text(_status.current.isEmpty
                            ? ''
                            : '当前版本 ${_status.current}'),
                      ),
                      OutlinedButton(
                        onPressed: busy ? null : () => _perform('check'),
                        child: Text(checking ? '正在检查…' : '检查更新'),
                      ),
                    ],
                  ),
                  if (available)
                    Row(
                      children: [
                        Expanded(child: Text('新版本 ${_status.target}')),
                        FilledButton(
                          onPressed: busy ? null : () => _perform('install'),
                          child: const Text('立即更新'),
                        ),
                      ],
                    ),
                  if (_status.state == 'latest' && !checking && error.isEmpty)
                    Text('已是最新版本（${_status.current}）'),
                  if (updating) const Text('正在更新，请稍候'),
                  if (error.isNotEmpty)
                    Text(error,
                        style: TextStyle(
                            color: Theme.of(context).colorScheme.error)),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}

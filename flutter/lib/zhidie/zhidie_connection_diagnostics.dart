import 'dart:async';
import 'dart:convert';

import 'package:crypto/crypto.dart' show sha256;
import 'package:flutter/material.dart';
import 'package:http/http.dart' as http;

import '../common.dart' show getHttpHeaders, isMacOS;
import '../models/platform_model.dart' show bind;
import 'zhidie_platform.dart';

const _consentKey = 'zhidie-connection-diagnostics';

String? _account({bool requireConsent = false}) {
  try {
    if (!zhidieDesktopClient || bind.isIncomingOnly()) return null;
    final consent = requireConsent ? bind.mainGetLocalOption(key: _consentKey) : null;
    if (consent != null && consent.isEmpty) return null;
    final info = jsonDecode(bind.mainGetLocalOption(key: 'user_info'));
    final name = info['name'];
    if (name is! String || name.isEmpty ||
        bind.mainGetLocalOption(key: 'access_token').isEmpty) return null;
    final owner = sha256.convert(utf8.encode(name)).toString();
    if (consent != null && consent != owner) return null;
    return owner;
  } catch (_) {
    return null;
  }
}

class ZhidieDiagnosticSetting extends StatelessWidget {
  const ZhidieDiagnosticSetting({super.key});

  @override
  Widget build(BuildContext context) {
    final owner = _account();
    if (owner == null) return const SizedBox.shrink();
    return StatefulBuilder(builder: (context, refresh) => SwitchListTile(
      title: const Text('自动上报连接失败'),
      subtitle: const Text('仅限本机当前账号。上报系统、版本、连接类型、失败阶段和错误码，'
          '平台按账号关联并保留 7 天。不发送文件名、路径或原始日志。'),
      value: bind.mainGetLocalOption(key: _consentKey) == owner,
      onChanged: (value) async {
        if (_account() != owner) return;
        try {
          await bind.mainSetLocalOption(key: _consentKey, value: value ? owner : '');
          if (bind.mainGetLocalOption(key: _consentKey) != (value ? owner : '')) {
            throw StateError('Setting not saved');
          }
        } catch (_) {
          if (context.mounted) {
            ScaffoldMessenger.maybeOf(context)?.showSnackBar(
                const SnackBar(content: Text('无法保存诊断设置，请重试')));
          }
        }
        if (context.mounted) refresh(() {});
      },
    ));
  }
}

enum _Reason { timeout, network, rejected, invalidReply, offline, signal, relay, unknown }

class ZhidieConnectionDiagnostic {
  final String _owner;
  final bool _file;
  static final _cooldown = Stopwatch();

  ZhidieConnectionDiagnostic._(this._owner, this._file);

  static ZhidieConnectionDiagnostic? start({required bool file}) {
    final owner = _account(requireConsent: true);
    if (owner == null) return null;
    return ZhidieConnectionDiagnostic._(owner, file);
  }

  void grantFailed([Object? error]) {
    final reason = switch (error) {
      null => _Reason.rejected,
      TimeoutException() => _Reason.timeout,
      FormatException() || TypeError() => _Reason.invalidReply,
      _ => _Reason.network,
    };
    unawaited(_report('grant', reason));
  }

  void transferTimedOut() => unawaited(_report('transfer', _Reason.timeout));

  void message(Map<String, dynamic> event) {
    if (!const {'error', 'relay-hint', 'relay-hint2'}.contains(event['type']) ||
        event['title'] != 'Connection Error') return;
    final text = event['text'];
    if (text is! String) return;
    final reason = switch (text) {
      'Remote desktop is offline' || 'Offline' => _Reason.offline,
      _ when text.startsWith('Failed to connect via rendezvous server') => _Reason.signal,
      _ when text.startsWith('Failed to connect via relay server') => _Reason.relay,
      _ when text.startsWith('Timed out') || text.toLowerCase().contains('timeout') => _Reason.timeout,
      _ => _Reason.unknown,
    };
    unawaited(_report('connect', reason));
  }

  Future<void> _report(String stage, _Reason reason) async {
    try {
      if (_cooldown.isRunning && _cooldown.elapsed < const Duration(minutes: 1)) return;
      _cooldown..reset()..start();
      final server = await bind.mainGetApiServer();
      final api = Uri.parse(server);
      if (api.scheme != 'https' || api.host != 'rdapi.fancr.top' || api.port != 443 ||
          api.userInfo.isNotEmpty || api.hasQuery || api.hasFragment ||
          (api.path.isNotEmpty && api.path != '/')) return;
      final build = jsonDecode(bind.mainZhidieUpdateStatus())['current_build'];
      if (build is! int || build < 1 || build > 1000000) return;
      final body = jsonEncode({
        'stage': stage, 'reason': reason == _Reason.invalidReply ? 'invalid_reply' : reason.name,
        'mode': _file ? 'file' : 'desktop',
        'os': isMacOS ? 'macos' : 'windows', 'build': build,
      });
      // A failed grant may mean the platform itself is unreachable. Keep only
      // the bounded event in memory and recheck consent before a single retry.
      for (var attempt = 0; attempt < 2; attempt++) {
        if (attempt > 0) {
          await Future<void>.delayed(const Duration(seconds: 30));
          if (await bind.mainGetApiServer() != server) return;
        }
        if (_account(requireConsent: true) != _owner) return;
        final client = http.Client();
        try {
          final request = http.Request('POST', api.resolve('/zhidie/connect/diagnostic'))
            ..followRedirects = false
            ..headers.addAll(getHttpHeaders())
            ..headers['Content-Type'] = 'application/json'
            ..body = body;
          await client.send(request).timeout(const Duration(seconds: 4));
          return;
        } on TimeoutException {
          continue;
        } on http.ClientException {
          continue;
        } finally {
          client.close();
        }
      }
    } catch (_) {
      // Diagnostics must never interrupt a connection or log transport details.
      return;
    }
  }
}

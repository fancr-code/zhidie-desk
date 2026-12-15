import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:http/http.dart' as http;
import 'package:url_launcher/url_launcher.dart';
import 'package:window_manager/window_manager.dart';

import '../common.dart' show getHttpHeaders;
import '../models/platform_model.dart';
import 'zhidie_addon_intro.dart' show ZhidieAddons;
import 'zhidie_agent_protocol_stub.dart'
    if (dart.library.io) 'zhidie_agent_protocol_native.dart';
import 'zhidie_platform.dart';
import 'zhidie_contact.dart';
import 'zhidie_error.dart';
import 'zhidie_glass.dart';
import 'zhidie_theme.dart';

Future<bool> _openAgent(Uri uri) =>
    zhidieAgentEnabled ? launchUrl(uri, mode: LaunchMode.externalApplication) : Future.value(false);

Future<String> _requestTicket(String id) =>
    zhidieAgentEnabled ? bind.mainZhidieAgentTicket(id: id) : Future.value('{}');

Future<String> _requestInstallStatus(String id) => zhidieAgentOnMac
    ? _macAgentRequest('install-status', id)
    : bind.mainZhidieAgentInstallStatus(id: id);

class _MacAgentDenied implements Exception {
  final String message;
  const _MacAgentDenied(this.message);
}

Future<String> _macAgentRequest(String action, String id) async {
  if (!zhidieAgentEnabled) return '{}';
  final headers = getHttpHeaders();
  final token = headers['Authorization'];
  final api = zhidieAgentDownloadUri(await bind.mainGetApiServer());
  if (api == null || !zhidieAgentEnabled || token != getHttpHeaders()['Authorization']) return '{}';
  final request = http.Request('POST', api.replace(path: '/zhidie/agent/$action'))
    ..followRedirects = false
    ..headers.addAll(headers)
    ..headers['Content-Type'] = 'application/json'
    ..bodyBytes = utf8.encode(jsonEncode({
      'id': id,
      'client': {'os': 'macos', 'arch': 'arm64'},
    }));
  final client = http.Client();
  try {
    final response = await client.send(request).then(http.Response.fromStream)
        .timeout(const Duration(seconds: 10));
    if (token != getHttpHeaders()['Authorization']) return '{"error":"登录账号已变化，请重新打开"}';
    return switch (response.statusCode) {
      200 => utf8.decode(response.bodyBytes),
      401 => throw const _MacAgentDenied('请重新登录'),
      403 => throw const _MacAgentDenied('这台云电脑未获授权'),
      _ => '{}',
    };
  } finally {
    client.close();
  }
}

Future<String> _requestInstall(String id, bool uninstall) =>
    zhidieAgentEnabled ? bind.mainZhidieAgentInstall(id: id, uninstall: uninstall) : Future.value('{}');

String _agentError(String message, String fallback) => switch (message) {
      '这台云电脑未获授权' => '这台云电脑未获授权，请确认租期或联系客服',
      '当前云电脑未获安装授权' || '安装授权已结束' || '尚未开通' =>
        '云端智能体未获授权，请联系客服确认开通情况',
      '安装包下载失败，请重试' || '安装包尚未发布，请稍后重试' ||
      '卸载程序执行失败，请重试' || '登录账号已变化，请重新打开' || '请重新登录' => message,
      _ => zhidieError(message, fallback: fallback),
    };

/// The desktop app is only ever offered from our own download site over HTTPS; anything else
/// the platform might send is dropped, and the page shows no download button.
Uri? zhidieAgentDownloadUri(String url) {
  final uri = Uri.tryParse(url.trim());
  if (uri == null || uri.scheme != 'https' || uri.userInfo.isNotEmpty || uri.hasPort ||
      uri.hasQuery || uri.hasFragment) {
    return null;
  }
  return uri.host == 'fancr.top' || uri.host.endsWith('.fancr.top') ? uri : null;
}

({Uri uri, String version})? _macDesktopRelease(dynamic reply) {
  if (reply case {'desktop': {'url': final String url}}) {
    final uri = zhidieAgentDownloadUri(url);
    if (uri != null && uri.path.toLowerCase().endsWith('.dmg')) {
      final version = reply['desktop']['version'];
      return (uri: uri, version: version is String ? version.trim() : '');
    }
  }
  return null;
}

class _AgentInstall {
  final bool wanted;
  final String state;
  final String version;
  final String error;
  // Whether a staff account may open the desktop app here: the PC is unsold, or it is sold and
  // 客服台 ticked this employee for it. The platform decides and refuses everything else.
  // null: a platform from before this field, or not a staff account.
  final bool? staffOpen;

  const _AgentInstall(this.wanted, this.state, this.version, this.error, {this.staffOpen});

  // Staff follow the platform's verdict even where the customer has the agent installed.
  // Without one, fall back to the installed check, so client and platform can ship in either order.
  bool get canOpen => staffOpen ?? installed;

  bool get installed => state == 'installed' && wanted;

  bool get busy =>
      state == 'pending' || state == 'installing' ||
      (state == 'installed' && !wanted);
}

class ZhidieAgentLink extends StatefulWidget {
  final List<(String, String)> devices;
  final bool Function() protocolRegistered;
  final Future<String> Function(String) requestTicket;
  final Future<bool> Function(Uri) openAgent;
  final Future<String> Function(String) requestInstallStatus;
  final Future<String> Function(String, bool) requestInstall;

  const ZhidieAgentLink({
    super.key,
    required this.devices,
    this.protocolRegistered = zhidieAgentProtocolRegistered,
    this.requestTicket = _requestTicket,
    this.openAgent = _openAgent,
    this.requestInstallStatus = _requestInstallStatus,
    this.requestInstall = _requestInstall,
  });

  @override
  State<ZhidieAgentLink> createState() => _ZhidieAgentLinkState();
}

class _ZhidieAgentLinkState extends State<ZhidieAgentLink> with WindowListener {
  late bool _registered = !zhidieAgentOnMac && widget.protocolRegistered();
  bool get _canOpen => zhidieAgentOnMac ? _registered : widget.protocolRegistered();
  String? _device;
  int? _launchRequest;
  bool get _launching => _launchRequest != null;
  String? _error;
  _AgentInstall? _install;
  String? _statusError;
  String? _requestError;
  bool _submitting = false;
  int _request = 0;
  Timer? _poll;
  // Where this account can download the desktop app; the platform sends it only to accounts
  // with the add-on, with every install status.
  Uri? _desktop;
  String _desktopVersion = '';
  String? _downloadError;

  @override
  void initState() {
    super.initState();
    windowManager.addListener(this);
    if (zhidieAgentOnMac) unawaited(_detectMacRegistration());
    _select(widget.devices.firstOrNull?.$1);
  }

  @override
  void didUpdateWidget(ZhidieAgentLink oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (!widget.devices.any((device) => device.$1 == _device)) {
      _select(widget.devices.firstOrNull?.$1);
    }
  }

  @override
  void dispose() {
    windowManager.removeListener(this);
    _poll?.cancel();
    super.dispose();
  }

  @override
  void onWindowFocus() => _detectRegistration();

  void _detectRegistration() {
    if (zhidieAgentOnMac) {
      unawaited(_detectMacRegistration());
      return;
    }
    final registered = widget.protocolRegistered();
    if (registered != _registered) setState(() => _registered = registered);
  }

  Future<void> _detectMacRegistration() async {
    bool registered;
    try {
      registered = await canLaunchUrl(Uri.parse('zhidie-agent://open'));
    } catch (_) {
      registered = false;
    }
    if (mounted && registered != _registered) setState(() => _registered = registered);
  }

  void _select(String? device) {
    _poll?.cancel();
    _request++;
    _device = device;
    _launchRequest = null;
    _error = null;
    _install = null;
    _statusError = null;
    _requestError = null;
    _submitting = false;
    // The link belongs to the status reply of the PC on screen: another PC, or none, starts
    // without one until its own reply brings it.
    _desktop = null;
    _desktopVersion = '';
    _downloadError = null;
    if (device != null) unawaited(_loadStatus(device));
  }

  Future<void> _loadStatus(String device) async {
    if (_submitting) return;
    _poll?.cancel();
    final request = ++_request;
    _AgentInstall? status;
    Uri? desktop;
    var desktopVersion = '';
    var error = '无法查看安装状态，请重试';
    var denied = false;
    try {
      final reply = jsonDecode(await widget.requestInstallStatus(device));
      if (reply case {
        'wanted': final bool wanted,
        'state': final String state,
        'version': final String version,
        'error': final String message,
      } when const ['none', 'pending', 'installing', 'installed', 'failed'].contains(state)) {
        status = _AgentInstall(wanted, state, version, message, staffOpen: reply['staff_open'] is bool ? reply['staff_open'] as bool : null);
        if (zhidieAgentOnMac) {
          var release = _macDesktopRelease(reply);
          if (release == null && mounted && request == _request) {
            release = _macDesktopRelease(jsonDecode(await _macAgentRequest('desktop-release', device)));
          }
          desktop = release?.uri;
          desktopVersion = release?.version ?? '';
        } else if (reply case {'desktop': {'url': final String url, 'version': final String release}}) {
          desktop = zhidieAgentDownloadUri(url);
          desktopVersion = release.trim();
        }
      } else if (reply case {'error': final String message} when message.isNotEmpty) {
        error = _agentError(message, error);
      }
    } on _MacAgentDenied catch (e) {
      denied = true;
      error = _agentError(e.message, error);
      // Polling stops here, so don't leave an endless "installing": show the refusal and 重试.
      if (status?.busy == true) status = null;
    } catch (_) {
      // A failed desktop lookup leaves the successful cloud status intact.
    }
    if (!mounted || request != _request) return;
    if (denied) unawaited(ZhidieAddons.refresh());
    final repeatedFailure = status == null && _statusError != null;
    setState(() {
      if (status != null || denied) _install = status;
      // A failed or refused status check takes the download link away with it.
      _desktop = desktop;
      _desktopVersion = desktopVersion;
      _statusError = status == null ? error : null;
    });
    if (!denied && _install?.busy == true) {
      _poll = Timer(Duration(seconds: repeatedFailure ? 30 : 5), () => _loadStatus(device));
    }
  }

  Future<void> _changeInstall(String device, bool uninstall) async {
    if (_submitting) return;
    if (uninstall) {
      final confirmed = await showDialog<bool>(
        context: context,
        builder: (context) => AlertDialog(
          title: const Text('卸载云端智能体？'),
          content: const Text('只卸载云端智能体程序，保留云电脑里的文件和数据。'),
          actions: [
            TextButton(onPressed: () => Navigator.pop(context, false), child: const Text('取消')),
            FilledButton(onPressed: () => Navigator.pop(context, true), child: const Text('确认卸载')),
          ],
        ),
      );
      if (confirmed != true || !mounted || _device != device || _submitting) return;
    }
    _poll?.cancel();
    final request = ++_request;
    setState(() {
      _submitting = true;
      _requestError = null;
    });
    String? error = '无法提交请求，请重试';
    try {
      final reply = jsonDecode(await widget.requestInstall(device, uninstall));
      if (reply case {'ok': true}) {
        error = null;
      } else if (reply case {'error': final String message} when message.isNotEmpty) {
        error = _agentError(message, '无法提交请求，请重试');
      }
    } catch (_) {
      // Use the message for a failed submission.
    }
    if (!mounted || request != _request) return;
    setState(() {
      _submitting = false;
      _requestError = error;
      if (error == null) {
        _install = _AgentInstall(!uninstall, 'pending', _install?.version ?? '', '');
      }
    });
    await _loadStatus(device);
  }

  Future<void> _download(Uri uri) async {
    var opened = false;
    try {
      opened = await widget.openAgent(uri);
    } catch (_) {
      // Shown as the same fixed message as a refused launch.
    }
    if (mounted) setState(() => _downloadError = opened ? null : '无法打开下载链接，请稍后重试');
  }

  Future<void> _open(String device) async {
    if (_launching) return;
    if (!_canOpen) {
      setState(() => _registered = false);
      return;
    }
    final request = _request;
    setState(() {
      _launchRequest = request;
      _error = null;
    });
    String? error = '网络错误，请稍后再试';
    var attemptedLaunch = false;
    try {
      final reply = jsonDecode(await widget.requestTicket(device));
      if (!mounted || _device != device || _launchRequest != request) return;
      if (reply case {'ticket': final String ticket} when ticket.trim().isNotEmpty) {
        if (!_canOpen) {
          setState(() {
            _registered = false;
            _launchRequest = null;
          });
          return;
        }
        final uri = Uri(
          scheme: 'zhidie-agent',
          host: 'open',
          queryParameters: {'device': device, 'ticket': ticket},
        );
        error = '未能打开知迭智能体，请检查软件安装后重试。';
        attemptedLaunch = true;
        if (await widget.openAgent(uri)) error = null;
      } else if (reply case {'error': final String message} when message.trim().isNotEmpty) {
        error = _agentError(message, '无法打开知迭智能体，请稍后重试');
      }
    } catch (_) {
      // The card displays a fixed error for this stage without exposing request data.
    }
    if (!mounted || _device != device || _launchRequest != request) return;
    setState(() {
      _launchRequest = null;
      if (zhidieAgentOnMac && attemptedLaunch && error != null) {
        _registered = false;
      } else {
        _error = error;
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    final devices = widget.devices;
    final selected = _device;
    final install = _install;
    final errorStyle = TextStyle(fontSize: 13, color: ZhidieColors.dangerText(context));
    final panel = ZhidieFrost(
      radius: 16,
      child: Padding(
        padding: const EdgeInsets.all(20),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            if (selected != null) ...[
              Container(
                decoration: BoxDecoration(
                  color: ZhidieColors.panel(context),
                  borderRadius: BorderRadius.circular(10),
                  border: Border.all(color: ZhidieColors.line(context)),
                ),
                child: DropdownButton<String>(
                  value: selected,
                  isExpanded: true,
                  padding: const EdgeInsets.symmetric(horizontal: 14),
                  underline: const SizedBox.shrink(),
                  style: Theme.of(context).textTheme.titleSmall,
                  items: [
                    for (final (id, label) in devices)
                      DropdownMenuItem(value: id, child: Text(label,
                          maxLines: 1, overflow: TextOverflow.ellipsis)),
                  ],
                  onChanged: _launching || _submitting
                      ? null
                      : (value) => setState(() => _select(value)),
                ),
              ),
              const SizedBox(height: 12),
              if (install == null && _statusError == null)
                const Text('正在查看安装状态…'),
              if (_statusError != null) ...[
                Text(_statusError!, style: errorStyle),
                TextButton(onPressed: _submitting ? null : () => _loadStatus(selected),
                    child: const Text('重试')),
              ],
              if (install != null) _installControls(selected, install),
              if (_requestError != null) Text(_requestError!, style: errorStyle),
              if (_registered && install?.canOpen == true) ...[
                const SizedBox(height: 16),
                FilledButton(
                  style: FilledButton.styleFrom(minimumSize: const Size(double.infinity, 48)),
                  onPressed: _launching || _submitting ? null : () => _open(selected),
                  child: const Text('打开知迭智能体'),
                ),
                if (_error != null) Text(_error!, style: errorStyle),
              ],
            ] else
              const Text('当前没有可选的云电脑。'),
            if (!_registered) ...[
              const Divider(height: 32),
              if (_desktop case final Uri uri) ...[
                const Text('这台电脑还没有安装知迭智能体。下载并安装后回到这里，会自动识别。'),
                const SizedBox(height: 8),
                FilledButton(
                  onPressed: () => _download(uri),
                  child: Text(_desktopVersion.isEmpty
                      ? '下载知迭智能体'
                      : '下载知迭智能体 $_desktopVersion'),
                ),
                if (_downloadError != null) Text(_downloadError!, style: errorStyle),
                TextButton(onPressed: _detectRegistration, child: const Text('已安装，重新检测')),
              ] else if (zhidieAgentOnMac && selected != null && install != null && _statusError == null) ...[
                Text('下载地址暂时无法获取', style: errorStyle),
                TextButton(onPressed: _submitting ? null : () => _loadStatus(selected),
                    child: const Text('重新查询')),
                TextButton(onPressed: _detectRegistration, child: const Text('已安装，重新检测')),
              ] else ...[
                // Only a status reply without a link means "not available to this account";
                // while the status is unknown, don't tell an entitled customer to subscribe.
                Text(_statusError != null || _install == null
                    ? '这台电脑还没有安装知迭智能体。'
                    : '这台电脑还没有安装知迭智能体。开通云端智能体后，可以在这里下载。'),
                TextButton(onPressed: _detectRegistration, child: const Text('重新检测')),
                const SizedBox(height: 12),
                const ZhidieContactCard(title: '联系知迭客服'),
              ],
            ],
          ],
        ),
      ),
    );
    return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      Text('云端智能体', style: Theme.of(context).textTheme.headlineSmall),
      const SizedBox(height: 8),
      Text('云端智能体和本机桥已移到独立软件「知迭智能体」。',
          style: TextStyle(fontSize: 13, height: 1.5, color: ZhidieColors.caption(context))),
      const SizedBox(height: 16),
      SizedBox(width: 520, child: panel),
    ]);
  }

  Widget _installControls(String device, _AgentInstall install) {
    if (_submitting || install.busy) {
      return Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Text(_submitting ? '正在提交…' : install.wanted ? '正在安装…' : '正在卸载…'),
          const SizedBox(height: 8),
          const LinearProgressIndicator(),
        ],
      );
    }
    final failed = install.state == 'failed';
    return Wrap(
      spacing: 12,
      runSpacing: 8,
      crossAxisAlignment: WrapCrossAlignment.center,
      children: [
        if (install.version.isNotEmpty)
          Text('已安装版本 ${install.version}', style: TextStyle(fontSize: 13,
              color: ZhidieColors.caption(context))),
        if (failed)
          Text(_agentError(install.error, '操作失败，请重试'),
              style: TextStyle(fontSize: 13, color: ZhidieColors.dangerText(context))),
        if (install.installed)
          OutlinedButton(
            style: OutlinedButton.styleFrom(foregroundColor: ZhidieColors.caption(context)),
            onPressed: _launching ? null : () => _changeInstall(device, true),
            child: const Text('卸载'),
          )
        else
          FilledButton(
            onPressed: () => _changeInstall(device, failed && !install.wanted),
            child: Text(failed ? '重试' : '安装'),
          ),
      ],
    );
  }
}

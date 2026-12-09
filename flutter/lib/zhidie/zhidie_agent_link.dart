import 'package:flutter/material.dart';
import 'package:url_launcher/url_launcher.dart';

import 'zhidie_agent_protocol_stub.dart'
    if (dart.library.io) 'zhidie_agent_protocol_native.dart';
import 'zhidie_contact.dart';
import 'zhidie_glass.dart';

Future<bool> _openAgent(Uri uri) =>
    launchUrl(uri, mode: LaunchMode.externalApplication);

class ZhidieAgentLink extends StatefulWidget {
  final List<(String, String)> devices;
  final bool Function() protocolRegistered;
  final Future<bool> Function(Uri) openAgent;

  const ZhidieAgentLink({
    super.key,
    required this.devices,
    this.protocolRegistered = zhidieAgentProtocolRegistered,
    this.openAgent = _openAgent,
  });

  @override
  State<ZhidieAgentLink> createState() => _ZhidieAgentLinkState();
}

class _ZhidieAgentLinkState extends State<ZhidieAgentLink> {
  late bool _registered = widget.protocolRegistered();
  String? _device;
  bool _launching = false;
  String? _error;

  Future<void> _open(String device) async {
    if (!widget.protocolRegistered()) {
      setState(() => _registered = false);
      return;
    }
    setState(() {
      _launching = true;
      _error = null;
    });
    final uri = Uri(
      scheme: 'zhidie-agent',
      host: 'open',
      queryParameters: {'device': device},
    );
    var opened = false;
    try {
      opened = await widget.openAgent(uri);
    } catch (error) {
      debugPrint('知迭智能体启动失败：${error.runtimeType}');
    }
    if (!mounted) return;
    setState(() {
      _launching = false;
      if (!opened) _error = '未能打开知迭智能体，请检查软件安装后重试。';
    });
  }

  @override
  Widget build(BuildContext context) {
    final devices = widget.devices;
    final selected = devices.any((device) => device.$1 == _device)
        ? _device
        : devices.firstOrNull?.$1;
    return ZhidieFrost(
      radius: 16,
      child: Padding(
        padding: const EdgeInsets.all(16),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text('云端智能体', style: Theme.of(context).textTheme.titleLarge),
            const SizedBox(height: 8),
            const Text('云端智能体和本机桥已移到独立软件「知迭智能体」。'),
            const SizedBox(height: 12),
            if (_registered) ...[
              if (selected != null)
                DropdownButton<String>(
                  value: selected,
                  items: [
                    for (final (id, label) in devices)
                      DropdownMenuItem(value: id, child: Text(label)),
                  ],
                  onChanged: _launching
                      ? null
                      : (value) => setState(() => _device = value),
                )
              else
                const Text('当前没有可选的云电脑。'),
              const SizedBox(height: 8),
              FilledButton(
                onPressed: selected == null || _launching
                    ? null
                    : () => _open(selected),
                child: const Text('打开知迭智能体'),
              ),
              if (_error != null) Text(_error!),
            ] else ...[
              const Text('知迭智能体即将推出，届时开通用户可在这里下载'),
              const SizedBox(height: 12),
              const ZhidieContactCard(title: '联系知迭客服'),
            ],
          ],
        ),
      ),
    );
  }
}

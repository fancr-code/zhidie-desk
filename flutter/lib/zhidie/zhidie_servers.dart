import 'package:flutter/material.dart';

import 'zhidie_glass.dart';
import 'zhidie_lan.dart';
import 'zhidie_t3_ssh.dart';
import 'zhidie_theme.dart';

/// 工具 → 服务器直连：每台云电脑经 SSH 连到的服务器。随虚拟局域网开通，不需要装 T3。
class ZhidieServersPanel extends StatelessWidget {
  final List<(String id, String name, bool? online)> devices;
  const ZhidieServersPanel({Key? key, required this.devices}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    final text = ZhidieColors.text(context);
    final sub = ZhidieColors.subText(context);
    final accent = ZhidieColors.accent(context);
    final lanOn = ZhidieLanStatus.read().enabled;
    return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      Text('服务器直连', style: TextStyle(fontSize: 20,
          fontWeight: FontWeight.w700, color: text)),
      const SizedBox(height: 6),
      Text('让云电脑经 SSH 连上你的服务器：在云电脑里打开终端就能操作；开通了云端智能体的，'
          '智能体在 T3 里也能直接上去写脚本、跑任务、查日志。',
          style: TextStyle(fontSize: 12.5, height: 1.6, color: sub)),
      Padding(
        padding: const EdgeInsets.only(top: 4),
        child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Icon(Icons.bolt_rounded, size: 15, color: accent),
          const SizedBox(width: 4),
          Expanded(child: Text('没有服务器？知迭提供计算服务器，联系客服开通后在这里添加即可。',
              style: TextStyle(fontSize: 12.5, height: 1.5, color: accent))),
        ]),
      ),
      if (!lanOn)
        Padding(
          padding: const EdgeInsets.only(top: 10),
          child: Row(children: [
            const Icon(Icons.info_outline, size: 16, color: ZhidieColors.orange),
            const SizedBox(width: 6),
            const Expanded(child: Text('添加和测试服务器前，请先打开本机的虚拟局域网。',
                style: TextStyle(fontSize: 12.5, color: ZhidieColors.orange))),
            TextButton(
              onPressed: () => showDialog<void>(context: context,
                  builder: (_) => const ZhidieLanDialog()),
              child: const Text('打开虚拟局域网'),
            ),
          ]),
        ),
      const SizedBox(height: 14),
      if (devices.isEmpty)
        Text('还没有可用的云电脑。', style: TextStyle(fontSize: 13, color: sub)),
      for (final (id, name, online) in devices) ...[
        ZhidieFrost(radius: 16, child: Padding(
          padding: const EdgeInsets.fromLTRB(16, 12, 12, 8),
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Row(children: [
              Text(name, style: TextStyle(fontSize: 15,
                  fontWeight: FontWeight.w700, color: text)),
              const SizedBox(width: 8),
              Text(online == true ? '在线' : online == false ? '离线' : '',
                  style: TextStyle(fontSize: 12,
                      color: online == true ? ZhidieColors.online : sub)),
            ]),
            ZhidieSshServers(key: ValueKey('servers-$id'), deviceId: id,
                enabled: online == true && lanOn, initiallyOpen: devices.length == 1),
          ]),
        )),
        const SizedBox(height: 12),
      ],
    ]);
  }
}

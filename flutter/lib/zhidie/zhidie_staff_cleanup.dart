import 'package:flutter/material.dart';

import 'zhidie_glass.dart';
import 'zhidie_theme.dart';

/// Staff 密钥与隐私. The platform lets only the leasing customer scan or clear
/// from here, so staff clean up in the cloud PC's own host app after connecting.
class ZhidieStaffCleanupList extends StatelessWidget {
  final List<(String, String)> devices; // (id, name)
  final Set<String> expiredIds;
  final ValueChanged<String> onConnect;

  const ZhidieStaffCleanupList(
      {super.key, required this.devices, required this.onConnect,
      this.expiredIds = const {}});

  @override
  Widget build(BuildContext context) {
    final text = ZhidieColors.text(context);
    final sub = ZhidieColors.caption(context);
    return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      Text('密钥与隐私', style: Theme.of(context).textTheme.headlineSmall),
      const SizedBox(height: 6),
      Text('租期结束后，请在知迭被控端使用「清除用户数据」。',
          style: TextStyle(fontSize: 13, height: 1.55, color: sub)),
      const SizedBox(height: 16),
      if (devices.isEmpty)
        Text('没有租期已结束的 Windows 云电脑。',
            style: TextStyle(fontSize: 13, color: sub))
      else
        ZhidieFrost(radius: 16, child: Column(children: [
          for (final (i, (id, name)) in devices.indexed) ...[
            if (i > 0) Divider(height: 1, indent: 16, endIndent: 16,
                color: text.withOpacity(.10)),
            Padding(
              padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 12),
              child: Row(children: [
                Icon(Icons.cloud_outlined, size: 18,
                    color: ZhidieColors.accent(context)),
                const SizedBox(width: 10),
                Expanded(child: Text(name, maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(fontSize: 14, fontWeight: FontWeight.w500,
                        color: text))),
                const SizedBox(width: 12),
                if (expiredIds.contains(id))
                  Text('已到期，无法连接', style: TextStyle(
                      fontSize: 13, color: ZhidieColors.dangerText(context)))
                else OutlinedButton(
                    onPressed: () => onConnect(id),
                    style: OutlinedButton.styleFrom(foregroundColor: ZhidieColors.accentText(context)),
                    child: const Text('连接')),
              ]),
            ),
          ],
        ])),
    ]);
  }
}

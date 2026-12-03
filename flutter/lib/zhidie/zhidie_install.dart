import 'package:flutter/material.dart';

import '../models/platform_model.dart';
import 'zhidie_theme.dart';

class ZhidieInstallBanner extends StatelessWidget {
  const ZhidieInstallBanner({Key? key}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    if (bind.mainIsInstalled() || bind.isDisableInstallation()) {
      return const SizedBox.shrink();
    }
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
      decoration: BoxDecoration(
        color: ZhidieColors.accent(context).withOpacity(0.08),
        border: Border(
          bottom: BorderSide(
              color: ZhidieColors.accent(context).withOpacity(0.1)),
        ),
      ),
      child: Row(children: [
        Icon(Icons.info_outline,
            size: 18, color: ZhidieColors.accent(context)),
        const SizedBox(width: 12),
        Expanded(
          child: Text('免安装运行中 · 安装后可开机自启并使用虚拟局域网',
              style: TextStyle(
                  fontSize: 13, color: ZhidieColors.subText(context))),
        ),
        const SizedBox(width: 12),
        TextButton(
          onPressed: () => bind.mainGotoInstall(),
          child: const Text('安装'),
        ),
      ]),
    );
  }
}

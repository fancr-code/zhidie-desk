import 'package:flutter/material.dart';

import 'zhidie_dialog_style.dart' show zhidieDialogBarrierColor, zhidieDialogBlur;
import 'zhidie_theme.dart';

export 'zhidie_elevation_native.dart'
    if (dart.library.html) 'zhidie_elevation_web.dart' show zhidieProcessElevated;

/// Any process on this PC can post WM_DROPFILES to an elevated window, so
/// while 知迭 runs elevated every drop that would upload asks first.
Future<bool> zhidieConfirmElevatedDrop(BuildContext context,
    {required List<String> paths, required String peerId,
    String peerName = ''}) async {
  final peer = peerName.isEmpty ? '对方（ID $peerId）' : '「$peerName」（ID $peerId）';
  final ok = await showDialog<bool>(
    context: context,
    barrierColor: zhidieDialogBarrierColor(Colors.black54),
    builder: (context) => zhidieDialogBlur(ZhidieElevatedDropDialog(
        paths: paths, peer: peer)),
  );
  return ok == true;
}

class ZhidieElevatedDropDialog extends StatelessWidget {
  final List<String> paths;
  final String peer;
  const ZhidieElevatedDropDialog(
      {Key? key, required this.paths, required this.peer})
      : super(key: key);

  @override
  Widget build(BuildContext context) => AlertDialog(
        title: Text('确认上传这 ${paths.length} 项到$peer？'),
        content: SizedBox(width: 480, child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            ConstrainedBox(
              constraints: const BoxConstraints(maxHeight: 200),
              child: SingleChildScrollView(child: SelectableText(paths.join('\n'),
                  style: const TextStyle(fontSize: 12.5, height: 1.5,
                      fontFamily: 'Consolas')))),
            const SizedBox(height: 12),
            Text('知迭正以管理员身份运行，拖进来的文件要你确认后才会上传。'
                '如果你没有拖文件，请点「取消」。',
                style: TextStyle(fontSize: 12, color: ZhidieColors.subText(context))),
          ],
        )),
        actions: [
          OutlinedButton(onPressed: () => Navigator.of(context).pop(false),
              child: const Text('取消')),
          FilledButton(onPressed: () => Navigator.of(context).pop(true),
              child: const Text('上传')),
        ],
      );
}

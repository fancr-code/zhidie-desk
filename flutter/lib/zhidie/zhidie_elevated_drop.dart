import 'package:flutter/material.dart';

import 'zhidie_dialog_style.dart' show zhidieDialogBarrierColor, zhidieDialogBlur;
import 'zhidie_theme.dart';

export 'zhidie_elevation_native.dart'
    if (dart.library.html) 'zhidie_elevation_web.dart' show zhidieProcessElevated;

final _driveAbsolute = RegExp(r'^[A-Za-z]:[\\/]');
// \\server\share only: \\?\ and \\.\ are device-namespace paths.
final _uncAbsolute = RegExp(r'^\\\\[^\\/?.][^\\/]*[\\/][^\\/]+');

/// A dropped path someone injected may be relative, and then nobody can tell
/// which folder it means: only full drive or UNC paths are kept.
List<String> zhidieAbsolutePaths(Iterable<String> paths) => [
      for (final path in paths)
        if (_driveAbsolute.hasMatch(path) || _uncAbsolute.hasMatch(path)) path,
    ];

/// Any process on this PC can post WM_DROPFILES to an elevated window, so
/// while 知迭 runs elevated every drop that would transfer files asks first.
/// [downloadTo] set: the drop downloads those paths from the peer into this
/// local folder instead of uploading.
Future<bool> zhidieConfirmElevatedDrop(BuildContext context,
    {required List<String> paths, required String peerId,
    String peerName = '', String? downloadTo}) async {
  final peer = peerName.isEmpty ? '对方（ID $peerId）' : '「$peerName」（ID $peerId）';
  final ok = await showDialog<bool>(
    context: context,
    barrierColor: zhidieDialogBarrierColor(Colors.black54, context),
    builder: (context) => zhidieDialogBlur(ZhidieElevatedDropDialog(
        paths: paths, peer: peer, downloadTo: downloadTo)),
  );
  return ok == true;
}

class ZhidieElevatedDropDialog extends StatelessWidget {
  final List<String> paths;
  final String peer;
  final String? downloadTo;
  const ZhidieElevatedDropDialog(
      {Key? key, required this.paths, required this.peer, this.downloadTo})
      : super(key: key);

  @override
  Widget build(BuildContext context) => AlertDialog(
        title: Text(downloadTo == null
            ? '确认上传这 ${paths.length} 项到$peer？'
            : '确认从$peer下载这 ${paths.length} 项到本机？'),
        content: SizedBox(width: 480, child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            ConstrainedBox(
              constraints: const BoxConstraints(maxHeight: 200),
              child: SingleChildScrollView(child: SelectableText(paths.join('\n'),
                  style: const TextStyle(fontSize: 12.5, height: 1.5,
                      fontFamily: 'Consolas')))),
            if (downloadTo != null) ...[
              const SizedBox(height: 10),
              SelectableText('保存到本机：$downloadTo', style: const TextStyle(
                  fontSize: 12.5, height: 1.5, fontFamily: 'Consolas')),
            ],
            const SizedBox(height: 12),
            Text('知迭正以管理员身份运行，拖进来的文件要你确认后才会传输。'
                '如果你没有拖文件，请点「取消」。',
                style: TextStyle(fontSize: 12, color: ZhidieColors.subText(context))),
          ],
        )),
        actions: [
          OutlinedButton(onPressed: () => Navigator.of(context).pop(false),
              child: const Text('取消')),
          FilledButton(onPressed: () => Navigator.of(context).pop(true),
              child: Text(downloadTo == null ? '上传' : '下载')),
        ],
      );
}

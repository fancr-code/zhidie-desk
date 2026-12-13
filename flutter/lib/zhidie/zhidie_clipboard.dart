import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';

import '../common.dart' show showToast;

Future<void> zhidieCopyText(BuildContext context, String text, String success) async {
  try {
    await Clipboard.setData(ClipboardData(text: text));
  } catch (_) {
    if (context.mounted) showToast('复制失败，请选中文字后手动复制');
    return;
  }
  if (context.mounted) showToast(success);
}

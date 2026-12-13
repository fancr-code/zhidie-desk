import 'dart:io' show Platform;

import 'package:flutter/material.dart';

import '../common.dart';
import '../models/platform_model.dart';
import 'zhidie_lan.dart';
import 'zhidie_theme.dart';
import 'zhidie_dialog_style.dart';

/// Entry for binding this cloud PC to the 知迭云电脑 platform. Shown only by the
/// host build (知迭云电脑被控端); staff use it with a one-time platform code.
class ZhidieEnrollButton extends StatefulWidget {
  final ValueChanged<String>? onBoundChanged;
  const ZhidieEnrollButton({Key? key, this.onBoundChanged}) : super(key: key);

  @override
  State<ZhidieEnrollButton> createState() => _ZhidieEnrollButtonState();
}

class _ZhidieEnrollButtonState extends State<ZhidieEnrollButton> {
  String _boundName = '';

  @override
  void initState() {
    super.initState();
    _refresh();
  }

  Future<void> _refresh() async {
    final name = await bind.mainZhidieBoundName();
    if (mounted) {
      setState(() => _boundName = name);
      widget.onBoundChanged?.call(name);
    }
  }

  @override
  Widget build(BuildContext context) {
    final bound = _boundName.isNotEmpty;
    return Column(mainAxisSize: MainAxisSize.min, children: [
      _buildButton(context, bound),
      if (!bind.mainIsInstalled())
        Text('安装后才能绑定平台',
            style: Theme.of(context).textTheme.bodySmall),
      const ZhidieLanHostLine(),
    ]);
  }

  Widget _buildButton(BuildContext context, bool bound) {
    return TextButton.icon(
      onPressed: bind.mainIsInstalled() ? () => _showDialog(context) : null,
      icon: Icon(bound ? Icons.cloud_done_outlined : Icons.cloud_outlined,
          size: 16),
      label: Text(bound ? '已绑定平台' : '绑定到云电脑平台',
          style: const TextStyle(fontSize: 12)),
      style: TextButton.styleFrom(
        foregroundColor: bound
            ? ZhidieColors.accent(context)
            : ZhidieColors.subText(context),
      ),
    );
  }

  void _showDialog(BuildContext context) {
    final code = TextEditingController();
    String error = '';
    bool busy = false;
    showDialog(
      context: context,
      barrierDismissible: false,
      builder: (ctx) => StatefulBuilder(builder: (ctx, setLocal) {
        Future<void> submit() async {
          setLocal(() {
            busy = true;
            error = '';
          });
          String res;
          try {
            res = await bind.mainZhidieEnroll(
                code: code.text.trim(), name: _placeholderName());
          } catch (_) {
            res = '绑定失败，请检查网络后重试';
          }
          if (!ctx.mounted) return;
          if (res.isEmpty) {
            Navigator.of(ctx).pop();
            await _refresh();
            showToast('绑定成功，平台可以把这台云电脑分配给客户了');
          } else {
            setLocal(() {
              busy = false;
              error = res;
            });
          }
        }

        // The host build's window is only 280 px wide, so the dialog has to
        // shrink and scroll.
        final width = MediaQuery.of(ctx).size.width;
        return zhidieDialogBlur(AlertDialog(
          scrollable: true,
          insetPadding: const EdgeInsets.all(8),
          title: zhidieDialogHeading(ctx, const Text('绑定到云电脑平台')),
          contentPadding: const EdgeInsets.all(24),
          content: SizedBox(
            width: (width - 64).clamp(180.0, 360.0),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(
                  '仅限平台的云电脑使用。绑定后本机会换成一个随机固定密码，'
                  '只把密码的哈希交给平台，任何人都看不到明文。',
                  style: TextStyle(fontSize: 14, color: ZhidieColors.subText(ctx)),
                ),
                const SizedBox(height: 8),
                Text('名称自动使用客服台的机位名。',
                    style: TextStyle(fontSize: 14, color: ZhidieColors.subText(ctx))),
                const SizedBox(height: 8),
                TextField(
                  controller: code,
                  decoration: const InputDecoration(labelText: '平台绑定码'),
                  onSubmitted: (_) => busy ? null : submit(),
                ),
                if (error.isNotEmpty) ...[
                  const SizedBox(height: 8),
                  Text(error, style: TextStyle(color: ZhidieColors.destructive(context))),
                ],
              ],
            ),
          ),
          actions: [
            OutlinedButton(
              onPressed: busy ? null : () => Navigator.of(ctx).pop(),
              child: const Text('取消'),
            ),
            ElevatedButton(
              onPressed: busy ? null : submit,
              child: busy
                  ? const SizedBox(
                      width: 16,
                      height: 16,
                      child: CircularProgressIndicator(strokeWidth: 2))
                  : const Text('绑定'),
            ),
          ],
        ));
      }),
    );
  }

  // The platform requires a name; the support console renames the device to its slot name.
  String _placeholderName() {
    final host = Platform.localHostname.trim();
    return host.isEmpty ? '云电脑' : host;
  }
}

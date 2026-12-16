import 'package:flutter/material.dart';
import 'zhidie_addon_intro.dart';
import 'zhidie_clipboard.dart';
import 'zhidie_theme.dart';

bool zhidieHasContact(ZhidieAddonState state) =>
    state.qr != null || state.wechat.isNotEmpty;

/// The 客服 WeChat set in 客服台; nothing when it is not set.
class ZhidieContactCard extends StatelessWidget {
  final String title;

  const ZhidieContactCard({Key? key, required this.title}) : super(key: key);

  @override
  Widget build(BuildContext context) => ValueListenableBuilder<ZhidieAddonState>(
        valueListenable: ZhidieAddons.state,
        builder: (context, state, _) =>
            zhidieHasContact(state) ? _card(context, state) : const SizedBox.shrink(),
      );

  Widget _card(BuildContext context, ZhidieAddonState state) {
    final accent = ZhidieColors.accent(context);
    final sub = ZhidieColors.caption(context);
    final qr = state.qr;
    return Container(
      padding: const EdgeInsets.all(16),
      decoration: macStyle(context)?.group ?? BoxDecoration(
        borderRadius: BorderRadius.circular(16),
        color: accent.withOpacity(0.08),
        border: Border.all(color: accent.withOpacity(0.3)),
      ),
      child: Row(children: [
        if (qr != null) ...[
          ClipRRect(
            borderRadius: BorderRadius.circular(8),
            child: Container(
              color: Colors.white, padding: const EdgeInsets.all(4),
              child: Image.memory(qr, width: 96, height: 96,
                  errorBuilder: (_, __, ___) => const SizedBox.shrink()),
            ),
          ),
          const SizedBox(width: 16),
        ],
        Expanded(child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Text(title, style: Theme.of(context).textTheme.titleMedium),
          const SizedBox(height: 4),
          Text(qr != null ? '用微信扫码添加客服' : '在微信里搜索微信号添加客服',
              style: TextStyle(fontSize: 13, color: sub)),
          if (state.wechat.isNotEmpty) ...[
            const SizedBox(height: 8),
            Wrap(spacing: 8, runSpacing: 6, crossAxisAlignment: WrapCrossAlignment.center,
                children: [
              SelectableText.rich(TextSpan(children: [
                TextSpan(text: '客服微信  ', style: TextStyle(fontSize: 13, color: sub)),
                TextSpan(text: state.wechat, style: TextStyle(fontSize: 14,
                    fontWeight: FontWeight.w700, color: ZhidieColors.text(context))),
              ])),
              TextButton.icon(
                style: TextButton.styleFrom(foregroundColor: ZhidieColors.accentText(context)),
                onPressed: () => zhidieCopyText(context, state.wechat,
                    '已复制客服微信号，去微信里添加吧'),
                icon: const Icon(Icons.copy_rounded, size: 15),
                label: const Text('复制'),
              ),
            ]),
          ],
        ])),
      ]),
    );
  }
}

Future<void> showZhidieContact(BuildContext context, String title) => showDialog<void>(
      context: context,
      builder: (context) => Dialog(
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 420),
          child: Padding(
            padding: const EdgeInsets.all(16),
            child: Column(mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.end, children: [
              ZhidieContactCard(title: title),
              const SizedBox(height: 8),
              TextButton(onPressed: () => Navigator.pop(context), child: const Text('关闭')),
            ]),
          ),
        ),
      ),
    );

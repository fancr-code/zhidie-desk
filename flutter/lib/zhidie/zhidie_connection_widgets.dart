import 'package:flutter/material.dart';
import 'package:get/get.dart';

import '../common.dart';
import '../desktop/pages/server_page.dart' show checkClickTime;
import '../models/chat_model.dart';
import '../models/platform_model.dart';
import '../models/server_model.dart';
import 'zhidie_theme.dart';

class ZhidieConnectionHeader extends StatelessWidget {
  final Client client;
  final RxInt elapsed;

  const ZhidieConnectionHeader({
    Key? key,
    required this.client,
    required this.elapsed,
  }) : super(key: key);

  @override
  Widget build(BuildContext context) {
    final fallback = CircleAvatar(
      radius: 23,
      backgroundColor: ZhidieColors.accent(context).withOpacity(0.10),
      child: Text(client.name.isEmpty ? '?' : client.name.characters.first,
          style: TextStyle(color: ZhidieColors.accent(context),
              fontSize: 22, fontWeight: FontWeight.w600)),
    );
    final canOpenPanel = client.authorized &&
        (client.type_() == ClientType.remote ||
            client.type_() == ClientType.file ||
            client.type_() == ClientType.camera);
    final kind = client.type_() == ClientType.file
        ? '文件传输'
        : client.type_() == ClientType.camera
            ? '摄像头'
            : client.type_() == ClientType.terminal
                ? '终端'
                : client.type_() == ClientType.portForward
                    ? '端口转发 · ${client.portForward}'
                    : '远程桌面';
    final status = client.disconnected
        ? '已断开'
        : client.authorized
            ? '已连接'
            : '请求连接本机';
    return Container(
      margin: const EdgeInsets.fromLTRB(5, 8, 5, 12),
      padding: const EdgeInsets.all(14),
      decoration: BoxDecoration(
        color: ZhidieColors.card(context),
        border: Border.all(color: ZhidieColors.line(context)),
        boxShadow: ZhidieColors.cardShadow(context),
        borderRadius: BorderRadius.circular(12),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(children: [
            const ZhidieLogo(size: 20),
            const SizedBox(width: 8),
            Text('知迭云电脑 · 连接管理',
                style: TextStyle(
                    color: ZhidieColors.subText(context),
                    fontSize: 12,
                    fontWeight: FontWeight.w500)),
          ]),
          const SizedBox(height: 12),
          Row(
            children: [
              buildAvatarWidget(
                    avatar: client.avatar,
                    size: 46,
                    borderRadius: 12,
                    fallback: fallback,
                  ) ??
                  fallback,
              const SizedBox(width: 10),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(client.name.isEmpty ? '远程用户' : client.name,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                            color: ZhidieColors.text(context),
                            fontSize: 16,
                            fontWeight: FontWeight.w600)),
                    Text('ID · ${client.peerId}',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                            color: ZhidieColors.subText(context), fontSize: 12)),
                  ],
                ),
              ),
              if (canOpenPanel)
                IconButton(
                  tooltip: client.type_() == ClientType.file ? '传输记录' : '聊天',
                  constraints: const BoxConstraints.tightFor(width: 30, height: 32),
                  padding: EdgeInsets.zero,
                  onPressed: () => checkClickTime(client.id, () {
                    if (client.type_() == ClientType.file) {
                      gFFI.chatModel.toggleCMFilePage();
                    } else {
                      gFFI.chatModel.toggleCMChatPage(
                          MessageKey(client.peerId, client.id));
                    }
                  }),
                  icon: Icon(
                    client.type_() == ClientType.file
                        ? Icons.folder_outlined
                        : Icons.chat_bubble_outline,
                    color: ZhidieColors.accent(context),
                    size: 19,
                  ),
                ),
            ],
          ),
          const SizedBox(height: 12),
          Row(children: [
            Icon(Icons.circle,
                size: 7,
                color: client.disconnected ? ZhidieColors.offline : ZhidieColors.online),
            const SizedBox(width: 6),
            Expanded(
              child: Text('$status · $kind',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(color: ZhidieColors.text(context), fontSize: 11)),
            ),
            if (client.authorized)
              Obx(() => Text(
                  formatDurationToTime(Duration(seconds: elapsed.value)),
                  style: TextStyle(color: ZhidieColors.subText(context), fontSize: 11))),
          ]),
        ],
      ),
    );
  }
}

BoxDecoration? zhidiePermissionDecoration(BuildContext context) {
  if (!isWindows) return null;
  return BoxDecoration(
    color: ZhidieColors.card(context),
    borderRadius: BorderRadius.circular(12),
    border: Border.all(color: ZhidieColors.line(context)),
    boxShadow: ZhidieColors.cardShadow(context),
  );
}

class ZhidiePermissionToggle extends StatelessWidget {
  final int clientId;
  final bool enabled;
  final bool canModify;
  final IconData icon;
  final Function(bool)? onChanged;

  const ZhidiePermissionToggle({
    Key? key,
    required this.clientId,
    required this.enabled,
    required this.canModify,
    required this.icon,
    required this.onChanged,
  }) : super(key: key);

  @override
  Widget build(BuildContext context) {
    final labels = {
      Icons.keyboard: '键盘鼠标',
      Icons.assignment_rounded: '剪贴板',
      Icons.volume_up_rounded: '声音',
      Icons.upload_file_rounded: '文件传输',
      Icons.restart_alt_rounded: '远程重启',
      Icons.videocam_rounded: '录制',
      Icons.block: '屏蔽输入',
      Icons.visibility_off: '隐私模式',
    };
    final label = labels[icon] ?? '连接权限';
    final accent = ZhidieColors.accent(context);
    return Tooltip(
      message: '$label：${enabled ? '已开启' : '已关闭'}${canModify ? '' : '（只读）'}',
      child: Semantics(
        label: label,
        toggled: enabled,
        enabled: canModify,
        child: Material(
          color: enabled ? accent.withOpacity(0.15) : Colors.transparent,
          borderRadius: BorderRadius.circular(9),
          child: InkWell(
            borderRadius: BorderRadius.circular(9),
            onTap: canModify
                ? () => checkClickTime(clientId, () => onChanged?.call(!enabled))
                : null,
            child: Opacity(
              opacity: canModify ? 1 : 0.5,
              child: Column(
                mainAxisAlignment: MainAxisAlignment.center,
                children: [
                  Icon(icon,
                      size: 19,
                      color: enabled ? accent : ZhidieColors.subText(context)),
                  const SizedBox(height: 3),
                  Text(label,
                      maxLines: 1,
                      style: TextStyle(
                          fontSize: 11,
                          fontWeight: enabled ? FontWeight.w600 : FontWeight.w400,
                          color: enabled ? accent : ZhidieColors.subText(context))),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class ZhidieConnectionButton extends StatelessWidget {
  final int clientId;
  final String text;
  final Widget? icon;
  final GestureTapCallback? onPressed;
  final GestureTapDownCallback? onTapDown;
  final String? tooltip;

  const ZhidieConnectionButton({
    Key? key,
    required this.clientId,
    required this.text,
    this.icon,
    this.onPressed,
    this.onTapDown,
    this.tooltip,
  }) : super(key: key);

  @override
  Widget build(BuildContext context) {
    const labels = {
      'Accept': '接受连接',
      'Accept and Elevate': '接受并提权',
      'Disconnect': '断开连接',
      'Cancel': '拒绝连接',
      'Close': '关闭',
      'Elevate': '提升权限',
      'Switch Sides': '切换控制方向',
      'Audio input': '音频输入',
      'Stop voice call': '结束通话',
      'Dismiss': '拒绝',
    };
    final primary = text == 'Accept' || text == 'Accept and Elevate';
    final neutral = text == 'Cancel' || text == 'Dismiss';
    final danger = text == 'Disconnect' || text == 'Stop voice call';
    final outlined = !primary && !danger;
    final background = danger
        ? ZhidieColors.danger
        : ZhidieColors.deepTeal;
    final foreground = outlined
        ? (neutral ? ZhidieColors.subText(context) : ZhidieColors.accent(context))
        : Colors.white;
    final actionIcon = icon;
    final buttonIcon = outlined && actionIcon is Icon
        ? Icon(actionIcon.icon,
            size: actionIcon.size,
            color: foreground,
            semanticLabel: actionIcon.semanticLabel,
            textDirection: actionIcon.textDirection)
        : actionIcon;
    final radius = BorderRadius.circular(10);
    final button = Padding(
      padding: const EdgeInsets.all(4),
      child: Material(
        color: outlined
            ? ZhidieColors.card(context)
            : primary
                ? Colors.transparent
                : background,
        shape: RoundedRectangleBorder(
          borderRadius: radius,
          side: BorderSide(
              color: outlined
                  ? ZhidieColors.line(context)
                  : Colors.transparent),
        ),
        child: InkWell(
          borderRadius: radius,
          onTap: () {
            final action = onPressed;
            if (action != null) checkClickTime(clientId, action);
          },
          onTapDown: (details) {
            final action = onTapDown;
            if (action != null) checkClickTime(clientId, () => action(details));
          },
          child: Ink(
            decoration: primary
                ? BoxDecoration(
                    gradient: ZhidieColors.brandGradient, borderRadius: radius)
                : null,
            child: ConstrainedBox(
            constraints: const BoxConstraints(minHeight: 36),
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
              child: Row(
                mainAxisAlignment: MainAxisAlignment.center,
                children: [
                  if (buttonIcon != null) ...[buttonIcon, const SizedBox(width: 6)],
                  Flexible(
                    child: Text(labels[text] ?? translate(text),
                        textAlign: TextAlign.center,
                        style: Theme.of(context).textTheme.labelLarge?.copyWith(
                            color: foreground, height: 1.2)),
                  ),
                ],
              ),
            ),
            ),
          ),
        ),
      ),
    );
    return tooltip == null
        ? button
        : Tooltip(message: translate(tooltip!), child: button);
  }
}

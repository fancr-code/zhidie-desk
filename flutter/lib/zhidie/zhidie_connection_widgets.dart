import 'package:flutter/material.dart';
import 'package:get/get.dart';
import 'package:provider/provider.dart';

import '../common.dart';
import '../consts.dart';
import '../desktop/pages/server_page.dart' show checkClickTime;
import '../desktop/widgets/windows_cm_window_position.dart';
import '../models/chat_model.dart';
import '../models/platform_model.dart';
import '../models/server_model.dart';
import 'zhidie_theme.dart';
import 'zhidie_glass.dart';

Widget zhidieCmBackdrop(Widget child) => !isWindows ? child
    : ZhidieBackdrop(child: child);

Color zhidieCmBackground(Color fallback) => isWindows ? Colors.transparent : fallback;

Widget zhidieCmAppIcon(Widget fallback) => isWindows ? const ZhidieLogo(size: 20) : fallback;

TextStyle zhidiePermissionHeadingStyle(TextStyle fallback) => isWindows
    ? const TextStyle(fontSize: 13, fontWeight: FontWeight.w600) : fallback;

class ZhidieCmLayout extends StatefulWidget {
  final Widget page;
  final WidgetBuilder sideBuilder;
  const ZhidieCmLayout({Key? key, required this.page, required this.sideBuilder})
      : super(key: key);

  @override
  State<ZhidieCmLayout> createState() => _ZhidieCmLayoutState();
}

class _ZhidieCmLayoutState extends State<ZhidieCmLayout> {
  @override
  void initState() {
    super.initState();
    if (!gFFI.chatModel.isShowCMSidePage) {
      setWindowsCmWindowBounds(kConnectionManagerWindowSizeClosedChat)
          .catchError((Object error) {
        debugPrint('CM compact window bounds unavailable: $error');
      });
    }
  }

  @override
  Widget build(BuildContext context) => Consumer<ChatModel>(
    builder: (context, chat, _) => LayoutBuilder(builder: (context, constraints) {
      final shown = chat.isShowCMSidePage;
      final stacked = shown && constraints.maxWidth < 520;
      Widget side = const SizedBox.shrink();
      if (shown) {
        final theme = Theme.of(context);
        side = ZhidieFrost(radius: 18, child: Theme(
          data: theme.copyWith(scaffoldBackgroundColor: Colors.transparent,
            canvasColor: Colors.transparent,
            colorScheme: theme.colorScheme.copyWith(background: Colors.transparent)),
          child: widget.sideBuilder(context)));
      }
      return Flex(direction: stacked ? Axis.vertical : Axis.horizontal,
        crossAxisAlignment: CrossAxisAlignment.stretch, children: [
        SizedBox(
          width: stacked ? null : shown
              ? constraints.maxWidth - kConnectionManagerWindowSizeClosedChat.width : 0,
          height: stacked ? constraints.maxHeight * .5 : null,
          child: side),
        Expanded(child: widget.page),
      ]);
    }));
}

class ZhidieConnectionCard extends StatelessWidget {
  final Widget Function() header;
  final Widget? Function() permissions;
  final Widget Function() controls;
  const ZhidieConnectionCard({Key? key, required this.header,
    required this.permissions, required this.controls}) : super(key: key);

  @override
  Widget build(BuildContext context) => Consumer<ServerModel>(
    builder: (context, model, _) {
      final permissionBoard = permissions();
      return SingleChildScrollView(
      padding: const EdgeInsets.all(12),
      child: ZhidieFrost(radius: 20, child: Padding(
        padding: const EdgeInsets.all(16),
        child: Column(mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          header(),
          if (permissionBoard != null) ...[
            const SizedBox(height: 18), permissionBoard,
          ],
          const SizedBox(height: 14),
          controls(),
        ]),
      )),
    );
    });
}

Widget zhidiePermissionGrid(GridView original) => !isWindows ? original : GridView.custom(
  padding: EdgeInsets.zero,
  physics: const NeverScrollableScrollPhysics(),
  gridDelegate: const SliverGridDelegateWithFixedCrossAxisCount(
    crossAxisCount: 4, mainAxisExtent: 64, mainAxisSpacing: 10, crossAxisSpacing: 10),
  childrenDelegate: original.childrenDelegate);

double zhidiePermissionBoardHeight(Client client) =>
    client.type_() == ClientType.camera ? 96 : 176;

bool zhidieConnectionCanChat(Client client) => isWindows && client.authorized &&
    !client.disconnected && (client.type_() == ClientType.remote ||
      client.type_() == ClientType.camera);

class ZhidieConnectionChatButton extends StatelessWidget {
  final Client client;
  const ZhidieConnectionChatButton({Key? key, required this.client}) : super(key: key);

  @override
  Widget build(BuildContext context) => ZhidieConnectionButton(clientId: client.id,
    text: 'Chat', icon: const Icon(Icons.chat_bubble_outline, size: 16),
    onPressed: () => gFFI.chatModel.toggleCMChatPage(MessageKey(client.peerId, client.id)));
}

class ZhidieConnectionHeader extends StatelessWidget {
  final Client client;
  final RxInt elapsed;
  const ZhidieConnectionHeader({Key? key, required this.client,
    required this.elapsed}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    final fallback = CircleAvatar(radius: 23,
      backgroundColor: ZhidieColors.accent(context).withOpacity(.10),
      child: Text(client.name.isEmpty ? '?' : client.name.characters.first,
        style: TextStyle(color: ZhidieColors.accent(context),
          fontSize: 22, fontWeight: FontWeight.w600)));
    final canOpenPanel = client.authorized &&
        (client.type_() == ClientType.file || (client.disconnected &&
          (client.type_() == ClientType.remote || client.type_() == ClientType.camera)));
    final kind = client.type_() == ClientType.file ? '文件传输'
        : client.type_() == ClientType.camera ? '摄像头'
        : client.type_() == ClientType.terminal ? '终端'
        : client.type_() == ClientType.portForward ? '端口转发 · ${client.portForward}'
        : '远程桌面';
    return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      Row(children: [
        buildAvatarWidget(avatar: client.avatar, size: 46, borderRadius: 23,
          fallback: fallback) ?? fallback,
        const SizedBox(width: 10),
        Expanded(child: Column(crossAxisAlignment: CrossAxisAlignment.start,
          children: [
          Text(client.name.isEmpty ? '远程用户' : client.name, maxLines: 1,
            overflow: TextOverflow.ellipsis, style: TextStyle(
              color: ZhidieColors.text(context), fontSize: 16, fontWeight: FontWeight.w600)),
          const SizedBox(height: 3),
          Text('ID ${client.peerId}', maxLines: 1, overflow: TextOverflow.ellipsis,
            style: TextStyle(color: ZhidieColors.subText(context), fontSize: 12)),
        ])),
        if (canOpenPanel) IconButton(
          tooltip: client.type_() == ClientType.file ? '传输记录' : '聊天',
          constraints: const BoxConstraints.tightFor(width: 30, height: 32),
          padding: EdgeInsets.zero,
          onPressed: () => checkClickTime(client.id, () {
            if (client.type_() == ClientType.file) {
              gFFI.chatModel.toggleCMFilePage();
            } else {
              gFFI.chatModel.toggleCMChatPage(MessageKey(client.peerId, client.id));
            }
          }),
          icon: Icon(client.type_() == ClientType.file ? Icons.folder_outlined
              : Icons.chat_bubble_outline, color: ZhidieColors.accent(context), size: 18)),
      ]),
      const SizedBox(height: 14),
      ZhidieFrost(radius: 14, child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 5),
        child: Obx(() {
          final duration = formatDurationToTime(Duration(seconds: elapsed.value));
          final status = client.disconnected ? '已断开'
              : client.authorized ? duration : '等待接受';
          return Text('$kind · $status', style: TextStyle(fontSize: 11,
            color: ZhidieColors.accent(context), fontWeight: FontWeight.w500));
        }),
      )),
    ]);
  }
}

BoxDecoration? zhidiePermissionDecoration(BuildContext context) =>
    isWindows ? const BoxDecoration() : null;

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
      Icons.keyboard: '键盘鼠标', Icons.assignment_rounded: '剪贴板',
      Icons.volume_up_rounded: '声音', Icons.upload_file_rounded: '文件传输',
      Icons.restart_alt_rounded: '远程重启', Icons.videocam_rounded: '录制',
      Icons.block: '屏蔽输入', Icons.visibility_off: '隐私模式',
    };
    final label = labels[icon] ?? '连接权限';
    final accent = ZhidieColors.accent(context);
    final button = Material(type: MaterialType.transparency,
      child: InkWell(borderRadius: BorderRadius.circular(21),
        onTap: canModify
            ? () => checkClickTime(clientId, () => onChanged?.call(!enabled)) : null,
        child: SizedBox(width: 42, height: 42, child: Icon(icon, size: 19,
          color: enabled ? Colors.white : ZhidieColors.subText(context)))));
    return Tooltip(
      message: '$label：${enabled ? '已开启' : '已关闭'}${canModify ? '' : '（只读）'}',
      child: Semantics(label: label, toggled: enabled, enabled: canModify,
        child: Column(mainAxisSize: MainAxisSize.min, children: [
            Opacity(opacity: canModify ? 1 : .5,
              child: enabled ? DecoratedBox(decoration: BoxDecoration(shape: BoxShape.circle,
              gradient: LinearGradient(begin: Alignment.topLeft, end: Alignment.bottomRight,
                colors: [ZhidieColors.tealLight, ZhidieColors.teal]),
              border: Border.all(color: Colors.white.withOpacity(.65), width: 1.2),
              boxShadow: [BoxShadow(color: accent.withOpacity(.16),
                offset: const Offset(0, 4), blurRadius: 10)]), child: button)
                : ZhidieFrost(radius: 21, child: button)),
            const SizedBox(height: 5),
            FittedBox(fit: BoxFit.scaleDown, child: Text(label,
              style: TextStyle(fontSize: 10, color: enabled ? accent
                  : ZhidieColors.subText(context)))),
          ]),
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
      'Accept': '接受连接', 'Accept and Elevate': '接受并提权',
      'Disconnect': '断开', 'Cancel': '拒绝连接', 'Close': '关闭',
      'Elevate': '提升权限', 'Switch Sides': '切换控制方向',
      'Audio input': '音频输入', 'Stop voice call': '结束通话',
      'Dismiss': '拒绝', 'Chat': '聊天',
    };
    final primary = text == 'Accept' || text == 'Accept and Elevate';
    final danger = text == 'Disconnect' || text == 'Stop voice call';
    final foreground = primary ? Colors.white : danger ? ZhidieColors.ink
        : ZhidieColors.accent(context);
    final actionIcon = icon;
    final buttonIcon = actionIcon is Icon ? Icon(actionIcon.icon,
      size: actionIcon.size ?? 16, color: foreground,
      semanticLabel: actionIcon.semanticLabel, textDirection: actionIcon.textDirection)
        : actionIcon;
    final radius = BorderRadius.circular(18);
    final content = Material(type: MaterialType.transparency,
      child: InkWell(borderRadius: radius,
        onTap: () {
          final action = onPressed;
          if (action != null) checkClickTime(clientId, action);
        },
        onTapDown: (details) {
          final action = onTapDown;
          if (action != null) checkClickTime(clientId, () => action(details));
        },
        child: SizedBox(height: 36, child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 10),
          child: Row(mainAxisAlignment: MainAxisAlignment.center, children: [
            if (buttonIcon != null) ...[buttonIcon, const SizedBox(width: 6)],
            Flexible(child: Text(labels[text] ?? translate(text), maxLines: 1,
              overflow: TextOverflow.ellipsis, style: TextStyle(color: foreground,
                fontSize: 13, fontWeight: FontWeight.w600))),
          ]),
        )),
      ));
    final surface = primary || danger ? DecoratedBox(
      decoration: BoxDecoration(borderRadius: radius,
        gradient: LinearGradient(begin: Alignment.topLeft, end: Alignment.bottomRight,
          colors: danger ? [ZhidieColors.softRedLight, ZhidieColors.softRed]
              : [ZhidieColors.indigo.withOpacity(.92), ZhidieColors.deepTeal.withOpacity(.92)]),
        border: Border.all(color: Colors.white.withOpacity(.55), width: 1.2)),
      child: content) : ZhidieFrost(radius: 18, child: content);
    final button = Padding(padding: const EdgeInsets.all(4), child: surface);
    return tooltip == null ? button
        : Tooltip(message: translate(tooltip!), child: button);
  }
}

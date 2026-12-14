import 'dart:async';
import 'dart:math' as math;
import 'dart:ui' show FontFeature;

import 'package:collection/collection.dart';
import 'package:flutter/material.dart';
import 'package:get/get.dart';
import 'package:provider/provider.dart';
import 'package:window_manager/window_manager.dart';
import 'package:window_size/window_size.dart' as window_size;

import '../common.dart';
import '../common/formatter/id_formatter.dart';
import '../consts.dart';
import '../desktop/pages/server_page.dart' show checkClickTime;
import '../desktop/widgets/windows_cm_window_position.dart';
import '../main.dart' show hideCmWindow;
import '../models/chat_model.dart';
import '../models/platform_model.dart';
import '../models/server_model.dart';
import 'zhidie_home_gate.dart' show kZhidieHostModeOption;
import 'zhidie_theme.dart';
import 'zhidie_glass.dart';

bool get useZhidieCmStyle => isWindows || isMacOS;

Widget zhidieCmBackdrop(Widget child) {
  if (!useZhidieCmStyle) return child;
  final backdrop = ZhidieBackdrop(child: child);
  return isWindows ? ZhidieCmShell(child: backdrop) : backdrop;
}

Color zhidieCmBackground(Color fallback) => useZhidieCmStyle ? Colors.transparent : fallback;

Widget zhidieCmAppIcon(Widget fallback) => isWindows ? const ZhidieLogo(size: 20) : fallback;

TextStyle zhidiePermissionHeadingStyle(TextStyle fallback) => useZhidieCmStyle
    ? const TextStyle(fontSize: 14, fontWeight: FontWeight.w600) : fallback;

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
    if (isWindows && !gFFI.chatModel.isShowCMSidePage && !_cmBar) {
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
        side = ZhidieFrost(radius: 16, child: Theme(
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
      return Align(alignment: const Alignment(0, -.2), child: SingleChildScrollView(
        padding: const EdgeInsets.all(12),
        child: Container(
          padding: const EdgeInsets.fromLTRB(16, 18, 16, 4),
          decoration: BoxDecoration(
            color: ZhidieColors.card(context).withOpacity(.94),
            borderRadius: BorderRadius.circular(16),
            boxShadow: ZhidieColors.cardShadow(context),
          ),
          child: Column(mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch, children: [
            header(),
            if (permissionBoard != null) ...[
              Divider(height: 32, color: ZhidieColors.line(context)),
              permissionBoard,
            ],
            Divider(height: 28, color: ZhidieColors.line(context)),
            controls(),
          ]),
        ),
      ));
    });
}

Widget zhidiePermissionGrid(GridView original) => !useZhidieCmStyle ? original : GridView.custom(
  padding: EdgeInsets.zero,
  physics: const NeverScrollableScrollPhysics(),
  gridDelegate: const SliverGridDelegateWithFixedCrossAxisCount(
    crossAxisCount: 4, mainAxisExtent: 64, mainAxisSpacing: 12, crossAxisSpacing: 6),
  childrenDelegate: original.childrenDelegate);

double zhidiePermissionBoardHeight(Client client) =>
    client.type_() == ClientType.camera ? 94 : 170;

bool zhidieConnectionCanChat(Client client) => useZhidieCmStyle && client.authorized &&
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

  String get _displayId {
    final id = client.peerId;
    if (!RegExp(r'^\d{10}$').hasMatch(id)) return formatID(id);
    return '${id.substring(0, 3)} ${id.substring(3, 6)} ${id.substring(6)}';
  }

  @override
  Widget build(BuildContext context) {
    final fallback = CircleAvatar(radius: 24,
      backgroundColor: ZhidieColors.teal,
      child: Text(client.name.isEmpty ? '?' : client.name.characters.first,
        style: const TextStyle(color: Colors.white,
          fontSize: 22, fontWeight: FontWeight.w600)));
    final canOpenPanel = client.authorized &&
        (client.type_() == ClientType.file || (client.disconnected &&
          (client.type_() == ClientType.remote || client.type_() == ClientType.camera)));
    final kind = client.type_() == ClientType.file ? '文件传输'
        : client.type_() == ClientType.camera ? '摄像头'
        : client.type_() == ClientType.terminal ? '终端'
        : client.type_() == ClientType.portForward ? '端口转发 · ${client.portForward}'
        : '远程桌面';
    final connected = client.authorized && !client.disconnected;
    final dot = connected || client.disconnected
        ? ZhidieColors.statusDot(context, connected) : ZhidieColors.warning(context);
    final statusColor = client.disconnected ? ZhidieColors.subText(context)
        : connected ? ZhidieColors.positiveText(context) : ZhidieColors.warningText(context);
    final statusStyle = TextStyle(fontSize: 12, color: statusColor,
        fontWeight: FontWeight.w500, fontFeatures: const [FontFeature.tabularFigures()]);
    final status = connected ? Obx(() {
      final duration = formatDurationToTime(Duration(seconds: elapsed.value));
      return Text('$kind · $duration', style: statusStyle);
    }) : Text(client.disconnected ? '已断开' : '等待接受', style: statusStyle);
    return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      Row(children: [
        buildAvatarWidget(avatar: client.avatar, size: 48, borderRadius: 24,
          fallback: fallback) ?? fallback,
        const SizedBox(width: 12),
        Expanded(child: Column(crossAxisAlignment: CrossAxisAlignment.start,
          children: [
          Text(client.name.isEmpty ? '远程用户' : client.name, maxLines: 1,
            overflow: TextOverflow.ellipsis, style: TextStyle(
              color: ZhidieColors.text(context), fontSize: 17, fontWeight: FontWeight.bold)),
          const SizedBox(height: 2),
          Text('ID $_displayId', maxLines: 1, overflow: TextOverflow.ellipsis,
            style: TextStyle(color: ZhidieColors.subText(context), fontSize: 12.5)),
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
        if (isWindows && connected) IconButton(
          tooltip: '收起为提示条',
          constraints: const BoxConstraints.tightFor(width: 30, height: 32),
          padding: EdgeInsets.zero,
          onPressed: () => checkClickTime(client.id, _collapseCm),
          icon: Icon(Icons.unfold_less_rounded,
              color: ZhidieColors.accent(context), size: 18)),
      ]),
      const SizedBox(height: 12),
      Padding(
        padding: const EdgeInsets.only(left: 60),
        child: Wrap(spacing: 8, runSpacing: 4,
          crossAxisAlignment: WrapCrossAlignment.center, children: [
            Container(
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 5),
              decoration: BoxDecoration(color: dot.withOpacity(.14),
                borderRadius: BorderRadius.circular(16)),
              child: Row(mainAxisSize: MainAxisSize.min, children: [
                Container(width: 7, height: 7,
                  decoration: BoxDecoration(shape: BoxShape.circle, color: dot)),
                const SizedBox(width: 6),
                Flexible(child: status),
              ]),
            ),
            if (!connected) Text(kind, style: TextStyle(fontSize: 12,
                color: ZhidieColors.subText(context))),
          ]),
      ),
    ]);
  }
}

BoxDecoration? zhidiePermissionDecoration(BuildContext context) =>
    useZhidieCmStyle ? const BoxDecoration() : null;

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
    final muted = ZhidieColors.subText(context);
    final button = Material(type: MaterialType.transparency,
      child: InkWell(borderRadius: BorderRadius.circular(21),
        onTap: canModify
            ? () => checkClickTime(clientId, () => onChanged?.call(!enabled)) : null,
        child: SizedBox.square(dimension: 42, child: Icon(icon, size: 20,
          color: enabled ? Colors.white : muted))));
    return Tooltip(
      message: '$label：${enabled ? '已开启' : '已关闭'}${canModify ? '' : '（只读）'}',
      child: Semantics(label: label, toggled: enabled, enabled: canModify,
        child: Opacity(opacity: canModify ? 1 : .70,
          child: Column(mainAxisSize: MainAxisSize.min, children: [
            DecoratedBox(decoration: BoxDecoration(
              shape: BoxShape.circle,
              color: enabled ? ZhidieColors.teal : null,
              border: enabled ? null : Border.all(color: muted.withOpacity(.42)),
            ), child: button),
            const SizedBox(height: 4),
            FittedBox(fit: BoxFit.scaleDown, child: Text(label,
              style: TextStyle(fontSize: 11.5,
                  color: enabled ? ZhidieColors.accentText(context) : muted))),
          ])),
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
      'Disconnect': '断开连接', 'Cancel': '拒绝连接', 'Close': '关闭',
      'Elevate': '提升权限', 'Switch Sides': '切换控制方向',
      'Audio input': '音频输入', 'Stop voice call': '结束通话',
      'Dismiss': '拒绝', 'Chat': '聊天',
    };
    final primary = text == 'Accept';
    final danger = text == 'Disconnect';
    final foreground = primary ? Colors.white : danger
        ? ZhidieColors.dangerText(context) : ZhidieColors.accentText(context);
    final actionIcon = icon;
    final buttonIcon = actionIcon is Icon ? Icon(actionIcon.icon,
      size: actionIcon.size ?? 16, color: foreground,
      semanticLabel: actionIcon.semanticLabel, textDirection: actionIcon.textDirection)
        : actionIcon;
    final radius = BorderRadius.circular(19);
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
        child: SizedBox(height: 38, child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 8),
          child: Row(mainAxisAlignment: MainAxisAlignment.center, children: [
            if (buttonIcon != null) ...[buttonIcon, const SizedBox(width: 6)],
            Flexible(child: Text(labels[text] ?? translate(text), maxLines: 1,
              overflow: TextOverflow.ellipsis, style: TextStyle(color: foreground,
                fontSize: 13, fontWeight: FontWeight.w600))),
          ]),
        )),
      ));
    final surface = DecoratedBox(
      decoration: BoxDecoration(borderRadius: radius,
        gradient: primary ? ZhidieColors.gradient(context) : null,
        border: primary ? null : Border.all(color: danger
            ? ZhidieColors.destructive(context).withOpacity(.42)
            : ZhidieColors.accent(context).withOpacity(.34))),
      child: content);
    final button = Padding(padding: const EdgeInsets.all(4), child: surface);
    return tooltip == null ? button
        : Tooltip(message: translate(tooltip!), child: button);
  }
}

const _cmBarSize = Size(440, 50);
// The bar is the default view of an active session; the full card is shown
// when the user expands it, a chat opens, or a connection needs a decision.
bool _cmBar = false;
bool _cmExpanded = false;
bool _cmBarPlaced = false;
final _cmPing = ValueNotifier<int>(0);

// A cloud PC hides the CM unless a second party (another peer) is connected,
// so the customer sees when someone else, e.g. support, joins their session.
final bool _cloudPc = bind.isIncomingOnly() ||
    bind.mainGetLocalOption(key: kZhidieHostModeOption) == 'Y';

int _cmParties(Iterable<Client> clients) =>
    clients.where((c) => !c.disconnected).map((c) => c.peerId).toSet().length;

bool zhidieCmKeepHidden() =>
    isWindows && (_cloudPc && _cmParties(gFFI.serverModel.clients) < 2 || _cmStillDismissed());

/// On a cloud PC everyone connected may operate its windows, so the remote
/// block and click-time checks are off there.
bool zhidieCmAcceptsRemoteInput() => isWindows && _cloudPc;

// The parties present when the CM was dismissed; a new party shows it again.
Set<String>? _cmDismissed;

Set<String> _cmPartyIds(Iterable<Client> clients) =>
    clients.where((c) => !c.disconnected).map((c) => c.peerId).toSet();

bool _cmStillDismissed() {
  final dismissed = _cmDismissed;
  if (dismissed == null) return false;
  if (_cmPartyIds(gFFI.serverModel.clients).every(dismissed.contains)) return true;
  _cmDismissed = null;
  return false;
}

/// X on a cloud PC hides the CM without disconnecting anyone.
Future<bool> zhidieCmDismiss() async {
  if (!zhidieCmAcceptsRemoteInput()) return false;
  _cmDismissed = _cmPartyIds(gFFI.serverModel.clients);
  await hideCmWindow();
  return true;
}

void _setCmExpanded(bool expanded) {
  _cmExpanded = expanded;
  _cmPing.value++;
}

Future<void> _collapseCm() async {
  if (gFFI.chatModel.isShowCMSidePage) await gFFI.chatModel.toggleCMSidePage();
  _setCmExpanded(false);
}

/// Called after upstream shows the CM window, which resizes it to the card.
Future<void> zhidieCmAfterShow() async {
  if (isWindows && _cmBar) await _placeCm(_cmBarSize, topCenter: true);
}

Future<void> _placeCm(Size size, {required bool topCenter}) async {
  window_size.PlatformWindow? window;
  try {
    window = await window_size.getWindowInfo();
  } catch (e) {
    debugPrint('CM window info unavailable: $e');
  }
  final screen = window?.screen;
  if (window == null || screen == null) {
    await windowManager.setSizeAlignment(size, Alignment.topCenter);
    return;
  }
  // Physical pixels, kept inside the work area so the taskbar stays clear.
  final scale = window.scaleFactor;
  final width = size.width * scale;
  final height = size.height * scale;
  final area = screen.visibleFrame;
  final frame = window.frame;
  final left = (topCenter ? area.left + (area.width - width) / 2
      : frame.center.dx - width / 2)
      .clamp(area.left, math.max(area.left, area.right - width)).toDouble();
  final top = (topCenter ? area.top + 10 * scale : frame.top)
      .clamp(area.top, math.max(area.top, area.bottom - height)).toDouble();
  try {
    if (await windowManager.isMinimized()) await windowManager.restore();
    await windowManager.setBounds(Rect.fromLTWH(left, top, width, height),
        ignoreDevicePixelRatio: true);
  } catch (e) {
    debugPrint('CM window bounds unavailable: $e');
  }
}

class ZhidieCmShell extends StatefulWidget {
  final Widget child;
  const ZhidieCmShell({Key? key, required this.child}) : super(key: key);

  @override
  State<ZhidieCmShell> createState() => _ZhidieCmShellState();
}

class _ZhidieCmShellState extends State<ZhidieCmShell> {
  final _since = <int, DateTime>{};
  bool? _lastBar;
  Timer? _clock;

  @override
  void initState() {
    super.initState();
    _cmPing.addListener(_refresh);
    _clock = Timer.periodic(const Duration(seconds: 1), (_) {
      if (_cmBar) _refresh();
    });
  }

  @override
  void dispose() {
    _clock?.cancel();
    _cmPing.removeListener(_refresh);
    super.dispose();
  }

  void _refresh() {
    if (mounted) setState(() {});
  }

  @override
  Widget build(BuildContext context) {
    final model = context.watch<ServerModel>();
    final chat = context.watch<ChatModel>();
    final active = model.clients.where((c) => !c.disconnected).toList();
    _since.removeWhere((id, _) => !active.any((c) => c.id == id && c.authorized));
    for (final client in active.where((c) => c.authorized)) {
      _since.putIfAbsent(client.id, DateTime.now);
    }
    if (model.clients.isEmpty) _cmExpanded = false;
    if (chat.isShowCMSidePage) _cmExpanded = true;
    final hidden = _cloudPc && _cmParties(model.clients) < 2;
    final bar = !hidden && model.clients.isNotEmpty && !_cmExpanded &&
        model.clients.any((c) => c.authorized) &&
        active.every((c) => c.authorized && !c.incomingVoiceCall);
    _cmBar = bar;
    if (bar != _lastBar) {
      final wasBar = _lastBar == true;
      _lastBar = bar;
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (zhidieCmKeepHidden()) return;
        if (bar) {
          _placeCm(_cmBarSize, topCenter: !_cmBarPlaced);
          _cmBarPlaced = true;
        } else if (wasBar && !gFFI.chatModel.isShowCMSidePage) {
          _placeCm(kConnectionManagerWindowSizeClosedChat, topCenter: false);
        }
      });
    }
    return Stack(fit: StackFit.expand, children: [
      Offstage(offstage: bar, child: widget.child),
      if (bar) _CmBar(clients: active.isEmpty ? model.clients : active,
          ended: active.isEmpty, newest: _cloudPc, since: _since),
    ]);
  }
}

Future<void> zhidieDisconnectAll(BuildContext context, List<Client> clients) async {
  final targets = clients.where((c) => c.authorized && !c.disconnected).toList();
  if (targets.isEmpty) return;
  // The compact window is only 50 px high. Keep the bar mounted behind the dialog.
  if (_cmBar) {
    await _placeCm(Size(_cmBarSize.width, kConnectionManagerWindowSizeClosedChat.height),
        topCenter: false);
    if (!context.mounted) return;
  }
  final dialog = DialogRoute<bool>(
    context: context,
    builder: (context) => AlertDialog(
      scrollable: true,
      title: const Text('断开以下全部连接？'),
      content: Text(targets.map((c) => c.name.isEmpty ? c.peerId :
          '${c.name}（${c.peerId}）').join('\n')),
      actions: [
        TextButton(onPressed: () => Navigator.pop(context), child: const Text('取消')),
        TextButton(onPressed: () => Navigator.pop(context, true),
            child: const Text('确认断开')),
      ],
    ),
  );
  final confirmed = await Navigator.of(context, rootNavigator: true).push(dialog);
  if (!context.mounted) return;
  if (confirmed == true) {
    for (final client in targets) {
      if (!client.disconnected && clients.contains(client)) {
        bind.cmCloseConnection(connId: client.id);
      }
    }
  }
  await dialog.completed;
  if (context.mounted && _cmBar) await _placeCm(_cmBarSize, topCenter: false);
}

class _CmBar extends StatelessWidget {
  final List<Client> clients;
  final bool ended;
  final bool newest;
  final Map<int, DateTime> since;
  const _CmBar({required this.clients, required this.ended,
    required this.newest, required this.since});

  Future<void> _close() async {
    for (final client in clients) {
      await bind.cmRemoveDisconnectedConnection(connId: client.id);
    }
    if (await bind.cmGetClientsLength() == 0) await windowManager.close();
  }

  @override
  Widget build(BuildContext context) {
    final ordered = newest ? clients.reversed : clients;
    final primary = ordered.firstWhereOrNull((c) =>
        c.type_() == ClientType.remote) ?? ordered.first;
    final name = primary.name.isEmpty ? '远程用户' : primary.name;
    final others = clients.where((c) => c.peerId != primary.peerId)
        .map((c) => c.peerId).toSet().length;
    final action = switch (primary.type_()) {
      ClientType.remote => '远程控制',
      ClientType.camera => '查看摄像头',
      ClientType.file => '传输文件',
      ClientType.terminal => '使用终端',
      _ => '端口转发',
    };
    final started = since[primary.id];
    final elapsed = started == null ? Duration.zero
        : DateTime.now().difference(started);
    final text = ZhidieColors.text(context);
    return ZhidieBackdrop(child: Stack(fit: StackFit.expand, children: [
      Positioned.fill(child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onPanStart: (_) => windowManager.startDragging(),
        child: const SizedBox.expand())),
      Padding(
        padding: const EdgeInsets.symmetric(horizontal: 14),
        child: Row(children: [
          Container(width: 8, height: 8, decoration: BoxDecoration(
              shape: BoxShape.circle,
              color: ZhidieColors.statusDot(context, !ended))),
          const SizedBox(width: 10),
          Expanded(child: IgnorePointer(child: Text.rich(TextSpan(children: ended ? [
            const TextSpan(text: '与 '),
            TextSpan(text: name,
                style: const TextStyle(fontWeight: FontWeight.w600)),
            const TextSpan(text: ' 的连接已结束'),
          ] : [
            const TextSpan(text: '正在被 '),
            TextSpan(text: name,
                style: const TextStyle(fontWeight: FontWeight.w600)),
            if (others > 0) TextSpan(text: ' 等 ${others + 1} 人'),
            TextSpan(text: ' $action · '),
            TextSpan(text: formatDurationToTime(elapsed),
                style: const TextStyle(
                    fontFeatures: [FontFeature.tabularFigures()])),
          ]), maxLines: 1, overflow: TextOverflow.ellipsis,
              style: TextStyle(fontSize: 13, color: text)))),
          const SizedBox(width: 8),
          Obx(() => _BarButton(
            label: '更多',
            icon: Icons.expand_more_rounded,
            badge: clients.any((c) => c.unreadChatMessageCount.value > 0),
            onTap: () => _setCmExpanded(true))),
          const SizedBox(width: 6),
          ended ? _BarButton(label: '关闭', onTap: _close) : _BarButton(
            label: '全部断开',
            danger: true,
            onTap: () => zhidieDisconnectAll(context, context.read<ServerModel>().clients)),
          if (!ended && zhidieCmAcceptsRemoteInput()) ...[
            const SizedBox(width: 2),
            IconButton(
              tooltip: '隐藏（不断开）',
              constraints: const BoxConstraints.tightFor(width: 30, height: 30),
              padding: EdgeInsets.zero,
              onPressed: zhidieCmDismiss,
              icon: Icon(Icons.close_rounded, size: 18,
                  color: ZhidieColors.subText(context))),
          ],
        ]),
      ),
    ]));
  }
}

class _BarButton extends StatelessWidget {
  final String label;
  final IconData? icon;
  final bool danger;
  final bool badge;
  final VoidCallback onTap;
  const _BarButton({required this.label, required this.onTap, this.icon,
    this.danger = false, this.badge = false});

  @override
  Widget build(BuildContext context) {
    final radius = BorderRadius.circular(15);
    final dark = ZhidieColors.isDark(context);
    final foreground = danger ? (dark ? Colors.white : ZhidieColors.danger)
        : ZhidieColors.accent(context);
    final content = Material(type: MaterialType.transparency,
      child: InkWell(borderRadius: radius, onTap: onTap,
        child: SizedBox(height: 30, child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 12),
          child: Row(mainAxisSize: MainAxisSize.min, children: [
            Text(label, style: TextStyle(fontSize: 12.5,
                fontWeight: FontWeight.w600, color: foreground)),
            if (icon != null) Icon(icon, size: 16, color: foreground),
            if (badge) Container(margin: const EdgeInsets.only(left: 4),
              width: 6, height: 6, decoration: BoxDecoration(
                shape: BoxShape.circle, color: ZhidieColors.destructive(context))),
          ]),
        ))));
    return danger ? DecoratedBox(
      decoration: BoxDecoration(borderRadius: radius,
        color: dark ? ZhidieColors.darkDangerFill : ZhidieColors.softRedLight.withOpacity(.55),
        border: Border.all(color: dark ? ZhidieColors.darkDanger.withOpacity(.32)
            : Colors.white.withOpacity(.7))),
      child: content) : ZhidieFrost(radius: 15, child: content);
  }
}

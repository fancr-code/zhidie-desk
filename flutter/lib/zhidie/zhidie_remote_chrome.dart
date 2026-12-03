import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:get/get.dart';

import '../common.dart';
import '../common/shared_state.dart';
import '../common/widgets/dialog.dart';
import '../common/widgets/toolbar.dart';
import '../consts.dart';
import '../desktop/pages/remote_page.dart';
import '../desktop/widgets/remote_toolbar.dart';
import '../desktop/widgets/tabbar_widget.dart';
import '../models/chat_model.dart';
import '../models/model.dart';
import '../models/platform_model.dart';
import '../models/state_model.dart';
import 'zhidie_glass.dart';
import 'zhidie_theme.dart';

class ZhidieRemoteChromeController extends ChangeNotifier {
  FFI? ffi;
  FocusNode? _remoteFocus;
  final _panelFocus = FocusScopeNode(debugLabel: 'zhidie control center');
  Timer? _clock;
  Worker? _peerReady;
  DateTime? _connectedAt;
  bool panelOpen = false;
  bool toolbarVisible = false;

  bool get ready => ffi?.ffiModel.pi.isSet.isTrue == true &&
      ffi!.ffiModel.waitForFirstImage.isFalse;

  void attach(FFI session, FocusNode remoteFocus) {
    if (!isWindows) return;
    ffi = session;
    _remoteFocus = remoteFocus;
    _peerReady = ever(session.ffiModel.pi.isSet, (bool ready) {
      if (ready && _connectedAt == null) {
        _connectedAt = DateTime.now();
        _clock = Timer.periodic(const Duration(seconds: 1), (_) => notifyListeners());
      }
      notifyListeners();
    });
    session.qualityMonitorModel.addListener(notifyListeners);
    session.ffiModel.addListener(notifyListeners);
  }

  String get duration {
    final seconds = _connectedAt == null ? 0
        : DateTime.now().difference(_connectedAt!).inSeconds;
    String pad(int n) => n.toString().padLeft(2, '0');
    return seconds < 3600 ? '${pad(seconds ~/ 60)}:${pad(seconds % 60)}'
        : '${seconds ~/ 3600}:${pad(seconds ~/ 60 % 60)}:${pad(seconds % 60)}';
  }

  String get quality {
    final direct = ffi?.ffiModel.direct;
    final delay = ffi?.qualityMonitorModel.data.delay;
    return [if (direct != null) direct ? '直连' : '中继',
      if (delay != null && delay.isNotEmpty) '$delay ms'].join(' · ');
  }

  void suspendInput() => _remoteFocus?.unfocus();

  void restoreInput() {
    if (_remoteFocus?.context != null) _remoteFocus!.requestFocus();
  }

  void togglePanel() {
    if (panelOpen) {
      closePanel();
    } else {
      if (!ready) return;
      suspendInput();
      panelOpen = true;
      notifyListeners();
      _panelFocus.requestFocus();
    }
  }

  void closePanel({bool restoreFocus = true}) {
    panelOpen = false;
    notifyListeners();
    if (restoreFocus) restoreInput();
  }

  void revealToolbar() {
    ffi?.inputModel.setRelativeMouseMode(false);
    toolbarVisible = true;
    closePanel();
  }

  @override
  void dispose() {
    _clock?.cancel();
    _peerReady?.dispose();
    ffi?.qualityMonitorModel.removeListener(notifyListeners);
    ffi?.ffiModel.removeListener(notifyListeners);
    _panelFocus.dispose();
    super.dispose();
  }
}

Widget zhidieRemoteToolbar(ZhidieRemoteChromeController chrome, Widget child) =>
    !isWindows ? child : AnimatedBuilder(animation: chrome, child: child,
      builder: (_, toolbar) => ExcludeFocus(excluding: !chrome.toolbarVisible,
        child: Offstage(offstage: !chrome.toolbarVisible, child: toolbar)));

class ZhidieRemoteTitleActions extends StatelessWidget {
  final DesktopTabController tabs;
  final Widget child;
  const ZhidieRemoteTitleActions({Key? key, required this.tabs,
    required this.child}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    if (!isWindows) return child;
    return Obx(() {
      final state = tabs.state.value;
      if (state.tabs.isEmpty || state.selected >= state.tabs.length) return child;
      final page = state.selectedTabInfo.page;
      if (page is! RemotePage) return child;
      final chrome = page.zhidieChrome;
      return AnimatedBuilder(animation: chrome, builder: (context, _) {
        final ffi = chrome.ffi;
        return Row(mainAxisSize: MainAxisSize.min, children: [
          if (ffi != null) Obx(() {
            final privacy = PrivacyModeState.find(page.id).value;
            if (ffi.ffiModel.pi.displaysCount.value <= 1 ||
                (privacy.isNotEmpty &&
                  !allowDisplaySwitchInPrivacyMode(ffi.ffiModel.pi, privacy))) {
              return const SizedBox.shrink();
            }
            final current = CurrentDisplayState.find(page.id).value;
            return MenuAnchor(
              onOpen: chrome.suspendInput,
              onClose: chrome.restoreInput,
              menuChildren: zhidieRemoteDisplayChoices(context, page.id, ffi),
              builder: (context, menu, _) => TextButton(
                style: TextButton.styleFrom(minimumSize: const Size(0, 30),
                  padding: const EdgeInsets.symmetric(horizontal: 6),
                  foregroundColor: ZhidieColors.text(context),
                  textStyle: const TextStyle(fontSize: 12)),
                onPressed: () => menu.isOpen ? menu.close() : menu.open(),
                child: Text('显示屏 ${current == kAllDisplayValue ? '全部' : current + 1} ▾'),
              ),
            );
          }),
          if (ffi != null) Tooltip(message: chrome.quality,
            child: Icon(Icons.signal_cellular_alt, size: 16,
              color: ZhidieColors.accent(context).withOpacity(
                ffi.ffiModel.pi.isSet.isFalse ? .35 :
                (double.tryParse(ffi.qualityMonitorModel.data.delay ?? '') ?? 0) > 150
                    ? .6 : 1))),
          Padding(padding: const EdgeInsets.symmetric(horizontal: 7),
            child: Text(chrome.duration, style: TextStyle(fontSize: 12,
              color: ZhidieColors.subText(context)))),
          TapRegion(groupId: chrome, child: SizedBox(width: 30,
            child: FittedBox(child: ZhidieGlassCircleButton(
            icon: Icons.tune_rounded, label: '控制中心',
            on: chrome.panelOpen, diameter: 30, showLabel: false,
            onTap: chrome.ready ? chrome.togglePanel : null)))),
          const SizedBox(width: 6),
          child,
        ]);
      });
    });
  }
}

Widget zhidieRemoteTabLabel(Widget child) => !isWindows ? child
    : DefaultTextStyle.merge(style: const TextStyle(fontWeight: FontWeight.w600),
      child: child);

void zhidieSelectRemoteTab(DesktopTabController tabs, String id) {
  if (!isWindows) return;
  for (final tab in tabs.state.value.tabs) {
    final page = tab.page;
    if (page is RemotePage && tab.key != id && page.zhidieChrome.panelOpen) {
      page.zhidieChrome.closePanel(restoreFocus: false);
    }
  }
}

class ZhidieRemoteChrome extends StatelessWidget {
  final ZhidieRemoteChromeController controller;
  final ToolbarState toolbarState;
  final Widget child;
  const ZhidieRemoteChrome({Key? key, required this.controller,
    required this.toolbarState, required this.child}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    if (!isWindows) return child;
    return AnimatedBuilder(animation: controller, child: child,
      builder: (context, remote) => Stack(fit: StackFit.expand, children: [
        remote!,
        Obx(() => stateGlobal.fullscreen.isTrue && !controller.panelOpen
            ? Positioned(top: 10, right: 14,
                child: ZhidieGlassCircleButton(icon: Icons.tune_rounded,
                  label: '控制中心', on: false, diameter: 30, showLabel: false,
                  onTap: controller.ready ? controller.togglePanel : null))
            : const SizedBox.shrink()),
        if (controller.panelOpen && controller.ffi != null)
          Positioned.fill(child: FocusScope(node: controller._panelFocus, autofocus: true,
            onKeyEvent: (node, event) {
              if (event.logicalKey == LogicalKeyboardKey.escape) {
                if (event is KeyDownEvent) controller.closePanel();
                return KeyEventResult.handled;
              }
              return KeyEventResult.ignored;
            },
            child: Stack(children: [
              Positioned.fill(child: GestureDetector(
                behavior: HitTestBehavior.opaque,
                onTap: controller.closePanel,
                child: const SizedBox.expand())),
              Positioned(top: 10, right: 14, bottom: 10,
                child: Align(alignment: Alignment.topRight,
                  child: SizedBox(width: 300,
                    child: TapRegion(groupId: controller,
                      onTapOutside: (_) => controller.closePanel(),
                      child: _ControlCenter(chrome: controller,
                        toolbarState: toolbarState))))),
            ]),
          )),
      ]));
  }
}

class _ControlCenter extends StatefulWidget {
  final ZhidieRemoteChromeController chrome;
  final ToolbarState toolbarState;
  const _ControlCenter({required this.chrome, required this.toolbarState});

  @override
  State<_ControlCenter> createState() => _ControlCenterState();
}

class _ControlCenterState extends State<_ControlCenter> {
  List<TRadioMenu<String>> _qualities = [];
  List<TRadioMenu<String>> _views = [];
  List<TToggleMenu> _toggles = [];
  FFI get ffi => widget.chrome.ffi!;

  @override
  void initState() {
    super.initState();
    _loadOptions();
  }

  Future<void> _loadOptions() async {
    if (!mounted) return;
    final qualities = await toolbarImageQuality(context, ffi.id, ffi);
    if (!mounted) return;
    final views = await toolbarViewStyle(context, ffi.id, ffi);
    if (!mounted) return;
    final toggles = await toolbarDisplayToggle(context, ffi.id, ffi);
    if (!mounted) return;
    setState(() {
      _qualities = qualities;
      _views = views;
      _toggles = toggles;
    });
  }

  void _run(VoidCallback action, {bool restoreFocus = true}) {
    widget.chrome.closePanel(restoreFocus: restoreFocus);
    action();
  }

  Widget _divider() => Container(height: 1,
    margin: const EdgeInsets.symmetric(vertical: 16),
    decoration: const BoxDecoration(gradient: LinearGradient(colors: [
      Colors.transparent, Color(0x66FFFFFF), Colors.transparent])));

  Widget _segment(String title, List<String> labels, List<String> values,
      List<TRadioMenu<String>> menus, {bool fullscreen = false}) {
    final selected = fullscreen && stateGlobal.fullscreen.isTrue ? 2
        : menus.isEmpty ? -1 : values.indexOf(menus.first.groupValue);
    return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      Text(title, style: const TextStyle(fontSize: 12, color: Color(0xE0FFFFFF))),
      const SizedBox(height: 8),
      ZhidieGlassSegmented(options: labels, selected: selected,
        onChanged: (i) async {
          if (fullscreen && i == 2) {
            stateGlobal.setFullscreen(!stateGlobal.fullscreen.value);
          } else {
            if (fullscreen && stateGlobal.fullscreen.isTrue) {
              stateGlobal.setFullscreen(false);
            }
            if (menus.isEmpty) return;
            if (fullscreen) {
              await bind.sessionSetViewStyle(sessionId: ffi.sessionId, value: values[i]);
              if (!mounted) return;
              ffi.canvasModel.updateViewStyle();
            } else {
              await bind.sessionSetImageQuality(sessionId: ffi.sessionId, value: values[i]);
            }
          }
          await _loadOptions();
        }),
    ]);
  }

  @override
  Widget build(BuildContext context) {
    final chrome = widget.chrome;
    final model = ffi.ffiModel;
    final controls = toolbarControls(context, ffi.id, ffi);
    final buttons = <Widget>[];
    void add(IconData icon, String label, VoidCallback? action, {bool on = false}) {
      buttons.add(ZhidieGlassCircleButton(icon: icon, label: label,
        on: on, onTap: action));
    }
    for (final menu in controls) {
      if (menu.child is Text &&
          (menu.child as Text).data == translate('Transfer file') &&
          model.permissions['file'] != false) {
        add(Icons.folder_open_rounded, '文件', menu.onPressed == null ? null
            : () => _run(menu.onPressed!));
      }
    }
    TToggleMenu? toggle(String actionId) {
      for (final menu in _toggles) {
        if (menu.actionId == actionId) return menu;
      }
      return null;
    }
    void addToggle(IconData icon, String label, TToggleMenu? menu,
        bool allowed) {
      if (menu == null || !allowed) return;
      add(icon, label, menu.onChanged == null ? null : () async {
        await bind.sessionToggleOption(sessionId: ffi.sessionId,
          value: menu.actionId == kShortcutActionToggleMute
              ? 'disable-audio' : 'disable-clipboard');
        if (!mounted) return;
        await _loadOptions();
      }, on: !menu.value);
    }
    addToggle(Icons.volume_up_rounded, '声音', toggle(kShortcutActionToggleMute),
      model.permissions['audio'] != false);
    add(Icons.chat_bubble_outline_rounded, '聊天', () => _run(() {
      ffi.chatModel.changeCurrentKey(MessageKey(ffi.id, ChatModel.clientModeID));
      ffi.chatModel.toggleChatOverlay();
    }, restoreFocus: false));
    for (final action in [
      (kShortcutActionScreenshot, Icons.screenshot_monitor_rounded, '截图'),
      (kShortcutActionSendCtrlAltDel, Icons.keyboard_rounded, 'Ctrl+Alt+Del'),
      (kShortcutActionInsertLock, Icons.lock_outline_rounded, '锁屏'),
    ]) {
      for (final menu in controls) {
        if (menu.actionId == action.$1) {
          add(action.$2, action.$3, menu.onPressed == null ? null
              : () => _run(menu.onPressed!));
        }
      }
    }
    addToggle(Icons.content_paste_rounded, '剪贴板',
      toggle(kShortcutActionToggleDisableClipboard),
      model.keyboard && model.permissions['clipboard'] != false);
    add(Icons.more_horiz_rounded, '更多', () async {
      await widget.toolbarState.init(ffi.sessionId);
      if (!mounted) return;
      if (widget.toolbarState.hide.isTrue) {
        await widget.toolbarState.switchHide(ffi.sessionId);
      }
      if (!mounted) return;
      if (widget.toolbarState.collapse.isTrue) {
        await widget.toolbarState.switchCollapse(ffi.sessionId);
      }
      if (mounted) chrome.revealToolbar();
    });
    return ZhidieGlass(radius: 30, tint: const Color(0x2E13243F),
      child: SingleChildScrollView(
        padding: const EdgeInsets.fromLTRB(18, 20, 18, 14),
        child: Column(mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start, children: [
          Row(children: [
            const Text('控制中心', style: TextStyle(fontSize: 15,
              fontWeight: FontWeight.w600)),
            const Spacer(),
            if (chrome.quality.isNotEmpty) Text('● ${chrome.quality}',
              style: const TextStyle(fontSize: 10, color: Color(0xE0FFFFFF))),
          ]),
          const SizedBox(height: 20),
          if (bind.mainGetBuildinOption(key: kOptionHideToolbarDisplaySettings) != 'Y') ...[
            _segment('画质', const ['流畅', '均衡', '清晰'], const [
              kRemoteImageQualityLow, kRemoteImageQualityBalanced,
              kRemoteImageQualityBest], _qualities),
            const SizedBox(height: 16),
            Obx(() => _segment('画面', const ['适应窗口', '原始比例', '全屏'], const [
              kRemoteViewStyleAdaptive, kRemoteViewStyleOriginal, 'fullscreen'],
              _views, fullscreen: true)),
          ],
          _divider(),
          Wrap(spacing: 8, runSpacing: 16, children: buttons.map((button) =>
            SizedBox(width: 60, child: button)).toList()),
          _divider(),
          Center(child: TextButton.icon(
            style: TextButton.styleFrom(foregroundColor: const Color(0xFFFFC2CB),
              textStyle: const TextStyle(fontSize: 13, fontWeight: FontWeight.w600,
                shadows: zhidieGlassTextShadow)),
            onPressed: () => _run(() async {
              if (!await showConnEndAuditDialogCloseCanceled(ffi: ffi)) {
                closeConnection(id: ffi.id);
              }
            }),
            icon: const Icon(Icons.power_settings_new_rounded, size: 17),
            label: const Text('断开连接'))),
        ]),
      ),
    );
  }
}

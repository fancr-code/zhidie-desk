import 'dart:async';

import 'package:desktop_multi_window/desktop_multi_window.dart';
import 'package:flutter/gestures.dart';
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
import '../main.dart' show kWindowId;
import '../models/chat_model.dart';
import '../models/model.dart';
import '../models/platform_model.dart';
import '../models/state_model.dart';
import 'zhidie_platform.dart';
import 'zhidie_drop_upload.dart';
import 'zhidie_glass.dart';
import 'zhidie_remote_layout.dart';
import 'zhidie_remote_more.dart';
import 'zhidie_theme.dart';
import 'zhidie_ui_prefs.dart';

String get _meteredRelayTip => zhidieMacClient && !zhidieDropUploadSupported
    ? '当前连接不能用剪贴板传文件，请点击「文件传输」。'
    : '当前连接不能用剪贴板传文件，请拖放上传或点击「文件传输」。';

class ZhidieRemoteChromeController extends ChangeNotifier {
  FFI? ffi;
  FocusNode? _remoteFocus;
  final _panelFocus = FocusScopeNode(debugLabel: 'zhidie control center');
  Timer? _clock;
  Worker? _peerReady;
  DateTime? _connectedAt;
  bool panelOpen = false;
  bool morePage = false;
  bool toolbarVisible = false;
  bool menuOpen = false;
  bool meteredRelay = false;
  bool _meteredRelayNoticed = false;

  bool get ready => ffi?.ffiModel.pi.isSet.isTrue == true &&
      ffi!.ffiModel.waitForFirstImage.isFalse;

  void attach(FFI session, FocusNode remoteFocus) {
    if (!zhidieDesktopClient) return;
    ffi = session;
    _remoteFocus = remoteFocus;
    _peerReady = everAll([session.ffiModel.pi.isSet, session.ffiModel.waitForFirstImage], (_) {
      if (session.ffiModel.pi.isSet.isTrue && _connectedAt == null) {
        _connectedAt = DateTime.now();
        _clock = Timer.periodic(const Duration(seconds: 1), (_) => _tick());
      }
      _tick();
    });
    session.qualityMonitorModel.addListener(notifyListeners);
    session.ffiModel.addListener(notifyListeners);
  }

  void _tick() {
    final session = ffi;
    if (session != null) {
      final metered = bind.sessionGetToggleOptionSync(
          sessionId: session.sessionId, arg: 'zhidie-metered-relay');
      if (metered && !_meteredRelayNoticed) {
        _meteredRelayNoticed = true;
        showToast(_meteredRelayTip, timeout: const Duration(seconds: 5));
      }
      meteredRelay = metered;
    }
    notifyListeners();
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

  void openMenu() {
    menuOpen = true;
    suspendInput();
    notifyListeners();
  }

  void closeMenu() {
    if (ffi == null) return;
    menuOpen = false;
    notifyListeners();
    if (panelOpen) {
      _panelFocus.requestFocus();
    } else {
      restoreInput();
    }
  }

  void bindPanelShortcut() {
    if (!zhidieDesktopClient) return;
    ffi?.shortcutModel.register(kShortcutActionToggleToolbar, togglePanel);
  }

  void restoreInput() {
    if (Get.isRegistered<DesktopTabController>()) {
      final tabs = Get.find<DesktopTabController>().state.value;
      if (tabs.tabs.isEmpty) return;
      final page = tabs.selectedTabInfo.page;
      if (page is RemotePage && page.zhidieChrome != this) return;
    }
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
    morePage = false;
    notifyListeners();
    if (restoreFocus) restoreInput();
  }

  Future<void> disconnect() async {
    final session = ffi;
    if (session == null) return;
    final id = session.id;
    closePanel();
    if (await showConnEndAuditDialogCloseCanceled(ffi: session)) return;
    if (identical(ffi, session) && !session.closed && session.id == id) {
      closeConnection(id: id);
    }
  }

  void showMorePage(bool more) {
    if (!ready) return;
    morePage = more;
    if (panelOpen) {
      notifyListeners();
    } else {
      togglePanel();
    }
  }

  @override
  void dispose() {
    _clock?.cancel();
    _peerReady?.dispose();
    ffi?.qualityMonitorModel.removeListener(notifyListeners);
    ffi?.ffiModel.removeListener(notifyListeners);
    ffi = null;
    _remoteFocus = null;
    _panelFocus.dispose();
    super.dispose();
  }
}

Widget zhidieRemoteToolbar(ZhidieRemoteChromeController chrome, Widget child) =>
    !zhidieDesktopClient ? child : AnimatedBuilder(animation: chrome, child: child,
      builder: (_, toolbar) => ExcludeFocus(excluding: !chrome.toolbarVisible,
        child: Offstage(offstage: !chrome.toolbarVisible, child: toolbar)));

class ZhidieRemoteTitleActions extends StatelessWidget {
  final DesktopTabController tabs;
  final Widget child;
  const ZhidieRemoteTitleActions({Key? key, required this.tabs,
    required this.child}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    if (!zhidieDesktopClient) return child;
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
                child: Text('显示器 ${current == kAllDisplayValue ? '全部' : current + 1} ▾'),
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

Widget zhidieRemoteTabLabel(Widget child) => !zhidieDesktopClient ? child
    : DefaultTextStyle.merge(style: const TextStyle(fontWeight: FontWeight.w600),
      child: child);

const _kQualityMonitorDefaulted = 'zhidie-quality-monitor-defaulted';

Future<void> zhidieInitializeQualityMonitor(FFI ffi, {required bool fresh}) async {
  // Builds before 9d94d6ae switched the monitor off on every new session and that
  // was saved per peer, so the brand default never reached peers connected
  // before. Switch it on once per peer; a later switch-off by the user sticks.
  if (zhidieDesktopClient && fresh && await bind.sessionGetFlutterOption(
      sessionId: ffi.sessionId, k: _kQualityMonitorDefaulted) != 'Y') {
    if (ffi.closed) return;
    if (await bind.sessionGetToggleOption(sessionId: ffi.sessionId,
        arg: 'show-quality-monitor') != true) {
      await bind.sessionToggleOption(sessionId: ffi.sessionId,
        value: 'show-quality-monitor');
    }
    if (ffi.closed) return;
    await bind.sessionSetFlutterOption(sessionId: ffi.sessionId,
      k: _kQualityMonitorDefaulted, v: 'Y');
  }
  if (!ffi.closed) await ffi.qualityMonitorModel.checkShowQualityMonitor(ffi.sessionId);
}

bool zhidieRemoteToolbarHidden(ZhidieRemoteChromeController chrome, bool hidden) =>
    hidden || (zhidieDesktopClient && !chrome.toolbarVisible);

Future<void> zhidieToggleRemoteToolbar(ZhidieRemoteChromeController chrome,
    ToolbarState toolbar, SessionID sessionId) async {
  if (zhidieDesktopClient) {
    chrome.showMorePage(true);
  } else {
    await toolbar.switchHide(sessionId);
  }
}

class ZhidieRemoteWindow extends StatelessWidget {
  final DesktopTabController tabs;
  final Future<bool> Function() onClose;
  final void Function(String, Offset, VoidCallback) onTabMenu;
  final Widget child;

  const ZhidieRemoteWindow({super.key, required this.tabs, required this.onClose,
    required this.onTabMenu, required this.child});

  @override
  Widget build(BuildContext context) => !zhidieDesktopClient ? child : Stack(
    fit: StackFit.expand, children: [Obx(() => Padding(
      padding: EdgeInsets.only(top: zhidieRemoteBarPinned.value ? kZhidieRemoteBarSpace : 0),
      child: child)), Obx(() {
      final state = tabs.state.value;
      if (state.tabs.isEmpty) return const SizedBox.shrink();
      final page = state.selectedTabInfo.page;
      if (page is! RemotePage) return const SizedBox.shrink();
      return Positioned.fill(child: _FloatingRemoteBar(
        key: ObjectKey(page), tabs: tabs, page: page, onClose: onClose,
        onTabMenu: onTabMenu));
    })]);
}

class _FloatingRemoteBar extends StatefulWidget {
  final DesktopTabController tabs;
  final RemotePage page;
  final Future<bool> Function() onClose;
  final void Function(String, Offset, VoidCallback) onTabMenu;

  const _FloatingRemoteBar({super.key, required this.tabs, required this.page,
    required this.onClose, required this.onTabMenu});

  @override
  State<_FloatingRemoteBar> createState() => _FloatingRemoteBarState();
}

class _FloatingRemoteBarState extends State<_FloatingRemoteBar> {
  // Each Windows window has its own isolate. The bar is recreated on tab changes.
  static (Duration, Offset)? _lastClose;
  PointerDownEvent? _tabPress;
  Timer? _hideTimer;
  Worker? _pinChanged;
  bool _visible = true;
  bool _inside = false;
  bool _ready = false;
  DateTime _holdUntil = DateTime.now().add(const Duration(seconds: 3));
  ZhidieRemoteChromeController get chrome => widget.page.zhidieChrome;
  bool get _pinned => zhidieRemoteBarPinned.value || chrome.panelOpen || chrome.menuOpen;

  @override
  void initState() {
    super.initState();
    chrome.addListener(_changed);
    _pinChanged = ever(zhidieRemoteBarPinned, (_) {
      for (final tab in widget.tabs.state.value.tabs) {
        final page = tab.page;
        if (page is RemotePage) page.zhidieChrome.ffi?.canvasModel.updateViewStyle();
      }
      _changed();
    });
    _scheduleHide();
  }

  void _changed() {
    if (!mounted) return;
    final ready = chrome.ready;
    if (ready && !_ready) {
      _holdUntil = DateTime.now().add(const Duration(seconds: 3));
      _visible = true;
      _scheduleHide();
    }
    _ready = ready;
    if (_pinned) {
      _hideTimer?.cancel();
      _visible = true;
    } else if (_hideTimer?.isActive != true && !_inside && _visible) {
      _scheduleHide();
    }
    setState(() {});
  }

  void _scheduleHide() {
    _hideTimer?.cancel();
    if (_inside || _pinned) return;
    final remaining = _holdUntil.difference(DateTime.now());
    _hideTimer = Timer(remaining > const Duration(seconds: 2)
        ? remaining : const Duration(seconds: 2), () {
      if (mounted && !_inside && !_pinned) setState(() => _visible = false);
    });
  }

  void _reveal() {
    if (chrome.ffi?.inputModel.relativeMouseMode.isTrue == true && !_pinned) return;
    if (!_visible) setState(() => _visible = true);
    _scheduleHide();
  }

  @override
  void dispose() {
    _hideTimer?.cancel();
    _pinChanged?.dispose();
    chrome.removeListener(_changed);
    super.dispose();
  }

  void _maximize() => toggleMaximize(false).then(stateGlobal.setMaximized);

  void _togglePin() {
    final pinned = !zhidieRemoteBarPinned.value;
    unawaited(zhidieSetUiPref(kZhidieRemoteBarPinnedOption, pinned ? 'Y' : 'N'));
  }

  Widget _button(IconData icon, String label, VoidCallback action,
      {bool close = false, bool on = false}) => SizedBox(width: 30, height: 30,
    child: IconButton(tooltip: label, padding: EdgeInsets.zero,
      style: IconButton.styleFrom(foregroundColor: close
        ? ZhidieColors.destructive(context)
        : on ? ZhidieColors.accent(context) : ZhidieColors.text(context),
        hoverColor: (close ? ZhidieColors.destructive(context)
            : ZhidieColors.accent(context)).withOpacity(.1)),
      onPressed: action, icon: Icon(icon, size: 17)));

  Widget _display(FFI ffi) => Obx(() {
    final privacy = PrivacyModeState.find(widget.page.id).value;
    if (ffi.ffiModel.pi.displaysCount.value <= 1 || (privacy.isNotEmpty &&
        !allowDisplaySwitchInPrivacyMode(ffi.ffiModel.pi, privacy))) {
      return const SizedBox.shrink();
    }
    final current = CurrentDisplayState.find(widget.page.id).value;
    return MenuAnchor(onOpen: chrome.openMenu, onClose: chrome.closeMenu,
      menuChildren: zhidieRemoteDisplayChoices(context, widget.page.id, ffi),
      builder: (context, menu, _) => TextButton(
        style: TextButton.styleFrom(foregroundColor: ZhidieColors.text(context),
          padding: const EdgeInsets.symmetric(horizontal: 8),
          minimumSize: const Size(0, 30), textStyle: const TextStyle(fontSize: 12)),
        onPressed: () => menu.isOpen ? menu.close() : menu.open(),
        child: Text('显示器 ${current == kAllDisplayValue ? '全部' : current + 1} ▾')));
  });

  void _closeTab(TabInfo tab, PointerDownEvent? press) {
    final close = tab.onTabCloseButton;
    if (close == null) return;
    if (press != null) {
      final last = _lastClose;
      if (last != null && press.timeStamp >= last.$1 &&
          press.timeStamp - last.$1 < const Duration(milliseconds: 500) &&
          (press.position - last.$2).distance <= 6) return;
      _lastClose = (press.timeStamp, press.position);
    }
    close();
  }

  Widget _session(TabInfo tab, bool selected) => Listener(
    onPointerDown: (event) {
      if (event.buttons == kMiddleMouseButton && tab.closable) {
        _closeTab(tab, event);
      }
    },
    child: GestureDetector(onSecondaryTapDown: (event) => _openTabMenu(tab, event.globalPosition),
      child: Container(margin: const EdgeInsets.only(right: 4),
      decoration: BoxDecoration(color: ZhidieColors.isDark(context)
          ? (selected ? ZhidieColors.darkSelected : ZhidieColors.darkInput.withOpacity(.65))
          : Colors.white.withOpacity(selected ? .82 : .22),
        borderRadius: BorderRadius.circular(14)),
      child: Row(mainAxisSize: MainAxisSize.min, children: [
        TextButton(style: TextButton.styleFrom(foregroundColor: ZhidieColors.text(context),
          minimumSize: const Size(0, 28), padding: const EdgeInsets.symmetric(horizontal: 9),
          textStyle: TextStyle(fontSize: 12,
            fontWeight: selected ? FontWeight.w600 : FontWeight.w400)),
          onPressed: () => widget.tabs.jumpToByKey(tab.key),
          child: ConstrainedBox(constraints: const BoxConstraints(maxWidth: 115),
            child: Text(DesktopTab.tablabelGetter(tab.label).value,
              overflow: TextOverflow.ellipsis))),
        if (tab.closable) SizedBox(width: 23, height: 28,
          child: Listener(onPointerDown: (event) {
              if (event.buttons == kPrimaryMouseButton) _tabPress = event;
            },
            onPointerCancel: (_) => _tabPress = null,
            child: IconButton(tooltip: '关闭会话', padding: EdgeInsets.zero,
              color: ZhidieColors.text(context), iconSize: 13,
              onPressed: tab.onTabCloseButton == null ? null : () {
                _closeTab(tab, _tabPress);
                _tabPress = null;
              }, icon: const Icon(Icons.close_rounded)))),
      ]))));

  void _openTabMenu(TabInfo tab, Offset position) {
    final page = tab.page;
    if (page is! RemotePage || !page.zhidieChrome.ready) return;
    chrome.openMenu();
    widget.onTabMenu(tab.key, position, chrome.closeMenu);
  }

  @override
  Widget build(BuildContext context) => Obx(() {
    final dark = ZhidieColors.isDark(context);
    final relative = chrome.ffi?.inputModel.relativeMouseMode.value ?? false;
    final show = _pinned || (_visible && !relative);
    final mac = macStyle(context);
    final inset = mac?.toolbarInset(context) ?? 8.0;
    final state = widget.tabs.state.value;
    final ffi = chrome.ffi;
    final delay = ffi?.qualityMonitorModel.data.delay;
    return Stack(children: [
      if (!relative) Positioned(top: 0, left: 0, right: 0, height: 6,
        child: MouseRegion(opaque: false, hitTestBehavior: HitTestBehavior.translucent,
          onEnter: (_) => _reveal(),
          onHover: (_) => _reveal(), child: const SizedBox.expand())),
      Positioned(top: 8, right: inset,
        left: zhidieMacClient && !stateGlobal.fullscreen.value && inset < 78 ? 78 : inset,
        child: ExcludeFocus(excluding: !show, child: IgnorePointer(ignoring: !show,
          child: AnimatedSlide(offset: show ? Offset.zero : const Offset(0, -1.4),
            duration: const Duration(milliseconds: 200), curve: Curves.easeInOut,
            child: AnimatedOpacity(opacity: show ? 1 : 0,
              duration: const Duration(milliseconds: 200),
            child: MouseRegion(onEnter: (_) {
              _inside = true;
              _hideTimer?.cancel();
            }, onExit: (_) { _inside = false; _scheduleHide(); },
              // Keep the controls readable over both the desktop and black letterboxing.
              child: ZhidieGlass(role: ZhidieGlassRole.toolbar, radius: 22, light: !dark,
                  tint: dark ? ZhidieColors.darkDialog.withOpacity(.95) : const Color(0xB8F4F8F7),
                  child: SizedBox(height: 44, child: Stack(fit: StackFit.expand, children: [
                    Positioned.fill(child: GestureDetector(behavior: HitTestBehavior.opaque,
                      onPanStart: (_) => startDragging(false), onDoubleTap: _maximize,
                      onPanCancel: zhidieMacClient ? () => setMovable(false, false) : null,
                      onPanEnd: zhidieMacClient ? (_) => setMovable(false, false) : null,
                      child: const SizedBox.expand())),
                    Padding(padding: const EdgeInsets.symmetric(horizontal: 10),
                      child: Row(children: [
                        const ZhidieLogo(size: 22), const SizedBox(width: 9),
                        Expanded(child: Align(alignment: Alignment.centerLeft,
                          child: SingleChildScrollView(scrollDirection: Axis.horizontal,
                          child: Row(mainAxisSize: MainAxisSize.min, children: [
                            if (state.tabs.length > 1)
                              for (final tab in state.tabs)
                                _session(tab, tab.key == state.selectedTabInfo.key)
                            else GestureDetector(onSecondaryTapDown: (event) =>
                              _openTabMenu(state.selectedTabInfo, event.globalPosition),
                              child: ConstrainedBox(constraints: const BoxConstraints(maxWidth: 180),
                                child: Text(DesktopTab.tablabelGetter(state.selectedTabInfo.label).value,
                                  overflow: TextOverflow.ellipsis,
                                  style: const TextStyle(fontSize: 14, fontWeight: FontWeight.w600)))),
                            Container(height: 16, width: 1, margin: const EdgeInsets.symmetric(horizontal: 9),
                              color: dark ? ZhidieColors.darkDivider : ZhidieColors.ink.withOpacity(.15)),
                            if (ffi != null) _display(ffi),
                            ZhidieGlass(role: ZhidieGlassRole.status, radius: 14, light: !dark,
                              tint: dark ? ZhidieColors.darkInput.withOpacity(.72) : null,
                              child: Padding(padding: const EdgeInsets.symmetric(horizontal: 9, vertical: 5),
                                child: Row(mainAxisSize: MainAxisSize.min, children: [
                                  Icon(Icons.signal_cellular_alt, size: 14, color: ZhidieColors.accent(context).withOpacity(
                                    (double.tryParse(delay ?? '') ?? 0) > 150 ? .6 : 1)),
                                  const SizedBox(width: 5),
                                  Text('${delay == null || delay.isEmpty ? '—' : delay} ms | ${chrome.duration}',
                                    style: const TextStyle(fontSize: 11)),
                                ]))),
                            const AddButton(),
                          ])))),
                        const SizedBox(width: 8),
                        TapRegion(groupId: chrome, child: DecoratedBox(
                          decoration: mac != null ? BoxDecoration(
                            color: chrome.panelOpen ? mac.selection : mac.primary,
                            borderRadius: ZhidieMacStyle.controlRadius,
                          ) : BoxDecoration(borderRadius: BorderRadius.circular(15),
                            color: chrome.panelOpen
                                ? (dark ? ZhidieColors.darkSelected : Colors.white) : null,
                            gradient: chrome.panelOpen ? null : dark
                                ? ZhidieColors.darkBrandGradient
                                : const LinearGradient(colors: [ZhidieColors.teal, ZhidieColors.deepTeal])),
                          child: Tooltip(message: '控制中心（可绑定“切换工具栏”快捷键）', child: TextButton.icon(
                            style: TextButton.styleFrom(backgroundBuilder: zhidiePlainButtonLayer,
                              foregroundColor: chrome.panelOpen
                              ? ZhidieColors.accent(context) : Colors.white,
                              minimumSize: const Size(0, 30), padding: const EdgeInsets.symmetric(horizontal: 10),
                              textStyle: const TextStyle(fontSize: 12, fontWeight: FontWeight.w600)),
                            onPressed: chrome.ready ? chrome.togglePanel : null,
                            icon: const Icon(Icons.tune_rounded, size: 16), label: const Text('控制中心'))))),
                        const SizedBox(width: 5),
                        _button(zhidieRemoteBarPinned.value ? Icons.push_pin_rounded
                            : Icons.push_pin_outlined,
                          zhidieRemoteBarPinned.value ? '取消固定顶栏' : '固定顶栏', _togglePin,
                          on: zhidieRemoteBarPinned.value),
                        if (!zhidieMacClient) ...[
                        _button(Icons.remove_rounded, '最小化',
                          () => WindowController.fromWindowId(kWindowId!).minimize()),
                        _button(stateGlobal.isMaximized.value ? Icons.filter_none_rounded
                            : Icons.crop_square_rounded,
                          stateGlobal.isMaximized.value ? '还原' : '最大化', _maximize),
                        _button(Icons.close_rounded, '关闭窗口', () async {
                          chrome.openMenu();
                          final close = await widget.onClose();
                          if (mounted) chrome.closeMenu();
                          if (close) Future.delayed(Duration.zero,
                            () => WindowController.fromWindowId(kWindowId!).close());
                        }, close: true),
                        ],
                      ])),
                  ]))))))))),
    ]);
  });
}

class ZhidieRemoteBarMenu extends StatefulWidget {
  final Widget child;
  final VoidCallback onClose;
  const ZhidieRemoteBarMenu({super.key, required this.child, required this.onClose});

  @override
  State<ZhidieRemoteBarMenu> createState() => _RemoteBarMenuState();
}

class _RemoteBarMenuState extends State<ZhidieRemoteBarMenu> {
  @override
  void dispose() {
    scheduleMicrotask(widget.onClose);
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => widget.child;
}

void zhidieSelectRemoteTab(DesktopTabController tabs, String id) {
  if (!zhidieDesktopClient) return;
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
    if (!zhidieDesktopClient) return child;
    return AnimatedBuilder(animation: controller, child: child,
      builder: (context, remote) => Stack(fit: StackFit.expand, children: [
        ZhidieDropUpload(chrome: controller, child: remote!),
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
              Positioned(top: zhidieRemoteBarPinned.value ? 8 : kZhidieRemoteBarSpace,
                right: (macStyle(context)?.toolbarInset(context) ?? 8) + 6, bottom: 10,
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

  Widget _divider() => macStyle(context) != null ? const Divider(height: 24)
      : Container(height: 1,
    margin: const EdgeInsets.symmetric(vertical: 16),
    decoration: BoxDecoration(gradient: LinearGradient(colors: [
      Colors.transparent,
      ZhidieColors.isDark(context) ? ZhidieColors.darkBorder : const Color(0x66FFFFFF),
      Colors.transparent])));

  Color get _labelColor => macStyle(context)?.secondary ?? (ZhidieColors.isDark(context)
      ? ZhidieColors.darkSecondary : const Color(0xE0FFFFFF));

  Widget _segment(String title, List<String> labels, List<String> values,
      List<TRadioMenu<String>> menus, {bool fullscreen = false}) {
    final selected = fullscreen && stateGlobal.fullscreen.isTrue ? 2
        : menus.isEmpty ? -1 : values.indexOf(menus.first.groupValue);
    return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      Text(title, style: TextStyle(fontSize: 12, color: _labelColor)),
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
        add(Icons.folder_open_rounded, '文件传输', menu.onPressed == null ? null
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
    add(Icons.more_horiz_rounded, '更多', () => chrome.showMorePage(true));
    final dark = ZhidieColors.isDark(context);
    final mac = macStyle(context);
    final detail = mac?.secondary ?? (dark ? ZhidieColors.darkSecondary : const Color(0xD9FFFFFF));
    return ZhidieGlass(radius: 30,
      tint: dark ? ZhidieColors.darkDialog.withOpacity(.94) : const Color(0x2E13243F),
      child: SingleChildScrollView(
        padding: const EdgeInsets.fromLTRB(18, 20, 18, 14),
        child: chrome.morePage ? ZhidieRemoteMore(ffi: ffi,
          onBack: () => chrome.showMorePage(false), onClose: _run)
        : Column(mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start, children: [
          Row(children: [
            const Text('控制中心', style: TextStyle(fontSize: 15,
              fontWeight: FontWeight.w600)),
            const Spacer(),
            if (chrome.quality.isNotEmpty) Text('● ${chrome.quality}',
              style: TextStyle(fontSize: 10, color: _labelColor)),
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
          Text('连接信息', style: TextStyle(fontSize: 12, color: detail)),
          const SizedBox(height: 9),
          Wrap(spacing: 12, runSpacing: 8, children: [
            ('延迟', ffi.qualityMonitorModel.data.delay, ' ms'),
            ('帧率', ffi.qualityMonitorModel.data.fps, ' fps'),
            ('速度', ffi.qualityMonitorModel.data.speed, ''),
            ('编码', ffi.qualityMonitorModel.data.codecFormat, ''),
          ].map((item) => SizedBox(width: 126,
            child: Text('${item.$1}  ${item.$2 == null || item.$2!.isEmpty ? '—' : '${item.$2}${item.$3}'}',
              maxLines: 1, overflow: TextOverflow.ellipsis,
              style: TextStyle(fontSize: 11, color: detail)))).toList()),
          if (chrome.meteredRelay) ...[
            const SizedBox(height: 10),
            Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
              Icon(Icons.info_outline_rounded, size: 14, color: _labelColor),
              const SizedBox(width: 6),
              Expanded(child: Text(_meteredRelayTip, style: TextStyle(
                  fontSize: 11, height: 1.4, color: _labelColor))),
            ]),
          ],
          _divider(),
          Wrap(spacing: 8, runSpacing: 16, children: buttons.map((button) =>
            SizedBox(width: 60, child: button)).toList()),
          _divider(),
          Center(child: TextButton.icon(
            style: TextButton.styleFrom(backgroundBuilder: zhidiePlainButtonLayer,
              foregroundColor: mac?.danger ?? (dark ? ZhidieColors.darkDanger : const Color(0xFFFFC2CB)),
              textStyle: TextStyle(fontSize: 13, fontWeight: FontWeight.w600,
                shadows: mac == null ? zhidieGlassTextShadow : null)),
            onPressed: chrome.disconnect,
            icon: const Icon(Icons.power_settings_new_rounded, size: 17),
            label: const Text('断开连接'))),
        ]),
      ),
    );
  }
}

Widget zhidieQualityMonitorOverlay(FFI ffi, ZhidieRemoteChromeController chrome,
    Widget Function(Widget child) wrap) => Positioned(right: 12, bottom: 12,
  child: wrap(AnimatedBuilder(animation: chrome, builder: (context, _) {
    final model = ffi.qualityMonitorModel;
    if (!model.show) return const SizedBox.shrink();
    final data = model.data;
    final fps = data.fps;
    final idle = fps == null || fps.replaceAll(' ', '').replaceAll('0', '').isEmpty;
    final direct = ffi.ffiModel.direct;
    final display = ffi.ffiModel.pi.tryGetDisplay();
    final lines = [
      chrome.duration,
      if (direct != null) direct ? '直连' : '中继',
      '${fps ?? '-'} fps',
      _zhidieBitrate(data.speed),
      idle || (data.delay?.isEmpty ?? true) ? '—' : '${data.delay} ms',
      [
        if (display != null && display.width > 0) '${display.width}×${display.height}',
        if (data.codecFormat != null) data.codecFormat!,
        if (data.chroma != null && data.chroma != '-') data.chroma!,
      ].join(' '),
    ].where((line) => line.isNotEmpty);
    final dark = ZhidieColors.isDark(context);
    return IgnorePointer(child: Container(
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 7),
      decoration: BoxDecoration(color: dark
          ? ZhidieColors.darkBackground.withOpacity(.84) : const Color(0x8C141414),
        borderRadius: BorderRadius.circular(6)),
      child: DefaultTextStyle(style: TextStyle(color: dark ? ZhidieColors.darkText : Colors.white,
          fontSize: 12, height: 1.5, fontFamily: 'Consolas',
          fontFamilyFallback: const ['Microsoft YaHei UI', 'monospace']),
        child: Column(crossAxisAlignment: CrossAxisAlignment.start,
          mainAxisSize: MainAxisSize.min,
          children: [for (final line in lines) Text(line)])),
    ));
  })));

String _zhidieBitrate(String? speed) {
  final kBps = double.tryParse(speed?.replaceAll('kB/s', '').trim() ?? '');
  if (kBps == null) return '- Kbps';
  final kbps = kBps * 8;
  return kbps >= 1000 ? '${(kbps / 1000).toStringAsFixed(1)} Mbps'
      : '${kbps.toStringAsFixed(1)} Kbps';
}

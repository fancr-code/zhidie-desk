import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:get/get.dart';

import '../common.dart';
import '../common/shared_state.dart';
import '../common/widgets/dialog.dart';
import '../common/widgets/toolbar.dart';
import '../consts.dart';
import '../models/chat_model.dart';
import '../models/model.dart';
import '../models/platform_model.dart';
import '../models/state_model.dart';
import 'zhidie_glass.dart';
import 'zhidie_remote.dart'
    show zhidieCapResolution, zhidieCapResolutions, zhidieLocalResolution;
import 'zhidie_theme.dart';

/// Second page of the control centre: everything the upstream floating
/// toolbar offered, which is never shown on Windows. Items come from the same
/// toolbar builders, so they follow the peer's platform and permissions.
class ZhidieRemoteMore extends StatefulWidget {
  final FFI ffi;
  final VoidCallback onBack;
  final void Function(VoidCallback action) onClose;
  const ZhidieRemoteMore({Key? key, required this.ffi, required this.onBack,
    required this.onClose}) : super(key: key);

  @override
  State<ZhidieRemoteMore> createState() => _ZhidieRemoteMoreState();
}

class _ZhidieRemoteMoreState extends State<ZhidieRemoteMore> {
  static int _tab = 0;
  List<TRadioMenu<String>> _codecs = [];
  List<TToggleMenu> _toggles = [];
  String _keyboardMode = '';
  Timer? _reload;

  FFI get ffi => widget.ffi;

  @override
  void initState() {
    super.initState();
    _load();
  }

  @override
  void dispose() {
    _reload?.cancel();
    super.dispose();
  }

  Future<void> _load() async {
    if (!mounted) return;
    final codecs = await toolbarCodec(context, ffi.id, ffi);
    if (!mounted) return;
    final cursor = await toolbarCursor(context, ffi.id, ffi);
    if (!mounted) return;
    final display = await toolbarDisplayToggle(context, ffi.id, ffi);
    if (!mounted) return;
    final mode = await bind.sessionGetKeyboardMode(sessionId: ffi.sessionId);
    if (!mounted) return;
    setState(() {
      _codecs = codecs;
      _toggles = [
        ...cursor,
        ...display.where((menu) =>
            menu.actionId != kShortcutActionToggleMute &&
            menu.actionId != kShortcutActionToggleDisableClipboard),
      ];
      _keyboardMode = mode ?? kKeyLegacyMode;
    });
  }

  // Toolbar callbacks are fire-and-forget; read the options back shortly after.
  void _reloadSoon() {
    _reload?.cancel();
    _reload = Timer(const Duration(milliseconds: 300), _load);
  }

  @override
  Widget build(BuildContext context) {
    return Column(mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start, children: [
      Row(children: [
        SizedBox(width: 28, child: FittedBox(child: ZhidieGlassCircleButton(
          icon: Icons.chevron_left_rounded, label: '返回', on: false,
          diameter: 30, showLabel: false, onTap: widget.onBack))),
        const SizedBox(width: 8),
        const Text('更多设置', style: TextStyle(fontSize: 15,
          fontWeight: FontWeight.w600)),
      ]),
      const SizedBox(height: 14),
      ZhidieGlassSegmented(options: const ['显示', '键盘鼠标', '操作'],
        selected: _tab, onChanged: (i) => setState(() => _tab = i)),
      ...switch (_tab) {
        0 => _display(context),
        1 => _keyboard(),
        _ => _actions(context),
      },
    ]);
  }

  List<Widget> _display(BuildContext context) {
    final model = ffi.ffiModel;
    final pi = model.pi;
    final settings =
        bind.mainGetBuildinOption(key: kOptionHideToolbarDisplaySettings) != 'Y';
    final defaultConn = ffi.connType == ConnType.defaultConn;
    final privacy = PrivacyModeState.find(ffi.id);
    final privacyModes = defaultConn &&
            (pi.features.privacyMode || privacy.isNotEmpty) &&
            (model.keyboard || privacy.isNotEmpty)
        ? toolbarPrivacyMode(privacy, context, ffi.id, ffi)
        : <TToggleMenu>[];
    return [
      if (defaultConn && pi.displays.length > 1) ...[
        _title('显示器'),
        ZhidieGlassSegmented(
          options: [for (var i = 0; i < pi.displays.length; i++) '显示器 ${i + 1}'],
          selected: pi.currentDisplay,
          onChanged: (i) => _switchDisplay(i)),
      ],
      if (defaultConn) ..._resolutions(),
      if (settings && _codecs.isNotEmpty) ...[
        _title('编码'),
        _chips([
          for (final menu in _codecs)
            _GlassChip(label: _text(menu.child),
              selected: menu.value == menu.groupValue,
              onTap: menu.onChanged == null ? null : () {
                menu.onChanged!(menu.value);
                _reloadSoon();
              }),
        ]),
      ],
      _list([
        if (settings)
          _MoreRow(label: const Text('自定义画质…'), arrow: true,
            onTap: () => widget.onClose(() async {
              await bind.sessionSetImageQuality(
                  sessionId: ffi.sessionId, value: kRemoteImageQualityCustom);
              customImageQualityDialog(ffi.sessionId, ffi.id, ffi);
            })),
        for (final menu in [..._toggles, ...privacyModes]) _toggle(menu),
      ]),
    ];
  }

  void _switchDisplay(int i) {
    final pi = ffi.ffiModel.pi;
    if (pi.currentDisplay == i) return;
    if (pi.isSupportMultiDisplay &&
        bind.sessionGetDisplaysAsIndividualWindows(sessionId: ffi.sessionId) ==
            'Y') {
      openMonitorInNewTabOrWindow(i, ffi.id, pi);
    } else {
      openMonitorInTheSameTab(i, ffi, pi);
    }
    setState(() {});
  }

  List<Widget> _resolutions() {
    final model = ffi.ffiModel;
    final pi = model.pi;
    final virtual = model.isVirtualDisplayResolution;
    if (!model.keyboard || pi.currentDisplay == kAllDisplayValue ||
        !(virtual || pi.resolutions.length > 1)) {
      return [];
    }
    final scale = pi.scaleOfDisplay(pi.currentDisplay);
    final rect = model.rect;
    final width = rect == null ? 0 : (rect.width / scale).toInt();
    final height = rect == null ? 0 : (rect.height / scale).toInt();
    final list = zhidieCapResolutions(pi.resolutions);
    final local = zhidieLocalResolution();
    final capped = local == null ? null : zhidieCapResolution(local);
    final Resolution? fit = capped != null && (virtual ||
            list.any((r) => r.width == capped.width && r.height == capped.height))
        ? capped : null;
    Widget chip(String label, int w, int h) => _GlassChip(label: label,
      selected: w == width && h == height,
      onTap: () async {
        if (w == width && h == height) return;
        await bind.sessionChangeResolution(sessionId: ffi.sessionId,
            display: pi.currentDisplay, width: w, height: h);
        if (mounted) setState(() {});
      });
    if (fit == null && list.isEmpty) return [];
    return [
      _title('分辨率（最高 1920×1080）'),
      _chips([
        if (fit != null) chip('适应本地 ${fit.width}×${fit.height}', fit.width, fit.height),
        for (final r in list)
          if (fit == null || r.width != fit.width || r.height != fit.height)
            chip('${r.width}×${r.height}', r.width, r.height),
      ]),
    ];
  }

  List<Widget> _keyboard() {
    final model = ffi.ffiModel;
    if (!model.keyboard) {
      return [const SizedBox(height: 16),
        Text('对方未允许键盘鼠标控制', style: _label)];
    }
    final pi = model.pi;
    final enabled = !model.viewOnly;
    String? modeOnly;
    if (isInputSourceFlutter && isDesktop) {
      if (bind.sessionIsKeyboardModeSupported(
          sessionId: ffi.sessionId, mode: kKeyMapMode)) {
        modeOnly = kKeyMapMode;
      } else if (bind.sessionIsKeyboardModeSupported(
          sessionId: ffi.sessionId, mode: kKeyLegacyMode)) {
        modeOnly = kKeyLegacyMode;
      }
    }
    final modes = [
      for (final mode in const [(kKeyMapMode, '映射'),
        (kKeyTranslateMode, '翻译'), (kKeyLegacyMode, '传统')])
        if ((modeOnly == null || mode.$1 == modeOnly) &&
            bind.sessionIsKeyboardModeSupported(
                sessionId: ffi.sessionId, mode: mode.$1) &&
            (!pi.isWayland || mode.$1 == kKeyMapMode))
          mode,
    ];
    List<dynamic> sources = [];
    try {
      final decoded = jsonDecode(bind.mainSupportedInputSource());
      if (decoded is List) sources = decoded;
    } catch (_) {}
    final viewModeEnabled = versionCmp(pi.version, '1.2.0') >= 0;
    return [
      if (modes.length > 1) ...[
        _title('键盘模式'),
        Opacity(opacity: enabled ? 1 : .45, child: ZhidieGlassSegmented(
          options: [for (final mode in modes) mode.$2],
          selected: modes.indexWhere((mode) => mode.$1 == _keyboardMode),
          onChanged: (i) async {
            if (!enabled) return;
            await bind.sessionSetKeyboardMode(
                sessionId: ffi.sessionId, value: modes[i].$1);
            await ffi.inputModel.updateKeyboardMode();
            await _load();
          })),
      ],
      if (sources.length > 1) ...[
        _title('输入源'),
        Opacity(opacity: enabled ? 1 : .45, child: ZhidieGlassSegmented(
          options: [for (final source in sources) translate('${source[1]}')],
          selected: sources.indexWhere(
              (source) => source[0] == stateGlobal.getInputSource()),
          onChanged: (i) async {
            if (!enabled) return;
            await stateGlobal.setInputSource(ffi.sessionId, '${sources[i][0]}');
            // Release native input like the upstream toolbar; see the macOS trade-offs in RemotePage.
            if (isMacOS) ffi.inputModel.enterOrLeave(false);
            await ffi.ffiModel.checkDesktopKeyboardMode();
            await ffi.inputModel.updateKeyboardMode();
            await _load();
          })),
      ],
      _list([
        _MoreRow(label: const Text('仅查看（不操作对方）'),
          trailing: _GlassSwitch(value: model.viewOnly),
          onTap: viewModeEnabled ? _toggleViewOnly : null),
        if ([kPeerPlatformWindows, kPeerPlatformMacOS, kPeerPlatformLinux]
            .contains(pi.platform))
          _MoreRow(label: const Text('显示我的光标'),
            trailing: _GlassSwitch(value: model.showMyCursor),
            onTap: _toggleShowMyCursor),
        for (final menu in toolbarKeyboardToggles(ffi)) _toggle(menu),
        if (isDesktop)
          _MoreRow(label: const Text('触控板速度…'), arrow: true,
            onTap: enabled ? () => widget.onClose(
                () => trackpadSpeedDialog(ffi.sessionId, ffi)) : null),
      ]),
    ];
  }

  Future<void> _toggleViewOnly() async {
    final model = ffi.ffiModel;
    await bind.sessionToggleOption(
        sessionId: ffi.sessionId, value: kOptionToggleViewOnly);
    final viewOnly = await bind.sessionGetToggleOption(
        sessionId: ffi.sessionId, arg: kOptionToggleViewOnly);
    model.setViewOnly(ffi.id, viewOnly ?? !model.viewOnly);
    final showMyCursor = await bind.sessionGetToggleOption(
        sessionId: ffi.sessionId, arg: kOptionToggleShowMyCursor);
    model.setShowMyCursor(showMyCursor ?? model.showMyCursor);
    if (mounted) setState(() {});
  }

  Future<void> _toggleShowMyCursor() async {
    final model = ffi.ffiModel;
    await bind.sessionToggleOption(
        sessionId: ffi.sessionId, value: kOptionToggleShowMyCursor);
    final showMyCursor = await bind.sessionGetToggleOption(
            sessionId: ffi.sessionId, arg: kOptionToggleShowMyCursor) ??
        !model.showMyCursor;
    model.setShowMyCursor(showMyCursor);
    if (showMyCursor && !model.viewOnly) {
      await bind.sessionToggleOption(
          sessionId: ffi.sessionId, value: kOptionToggleViewOnly);
      final viewOnly = await bind.sessionGetToggleOption(
          sessionId: ffi.sessionId, arg: kOptionToggleViewOnly);
      model.setViewOnly(ffi.id, viewOnly ?? true);
    }
    if (mounted) setState(() {});
  }

  List<Widget> _actions(BuildContext context) {
    final model = ffi.ffiModel;
    final recording = ffi.recordingModel;
    final showRecord =
        bind.mainGetLocalOption(key: kOptionHideRecordingButton) != 'Y' &&
            (recording.start || model.permissions['recording'] != false);
    final voiceCall =
        bind.mainGetBuildinOption(key: kOptionHideToolbarVoiceCall) != 'Y';
    const onPageOne = [kShortcutActionScreenshot,
      kShortcutActionSendCtrlAltDel, kShortcutActionInsertLock];
    final controls = toolbarControls(context, ffi.id, ffi).where((menu) =>
        !menu.divider && !onPageOne.contains(menu.actionId) &&
        _text(menu.child) != translate('Transfer file'));
    return [
      _list([
        if (showRecord)
          AnimatedBuilder(animation: recording, builder: (_, __) => _MoreRow(
            label: Text(recording.start ? '正在录屏' : '开始录屏'),
            trailing: _GlassSwitch(value: recording.start),
            onTap: () => recording.toggle())),
        if (voiceCall)
          Obx(() {
            final status = ffi.chatModel.voiceCallStatus.value;
            final active = status == VoiceCallStatus.connected ||
                status == VoiceCallStatus.waitingForResponse;
            return _MoreRow(
              label: Text(status == VoiceCallStatus.connected ? '结束语音通话'
                  : active ? '取消语音通话（等待对方接听）' : '语音通话'),
              arrow: true,
              onTap: () => active
                  ? bind.sessionCloseVoiceCall(sessionId: ffi.sessionId)
                  : bind.sessionRequestVoiceCall(sessionId: ffi.sessionId));
          }),
        for (final menu in controls)
          _MoreRow(label: menu.child, arrow: true,
            danger: menu.actionId == kShortcutActionRestartRemote,
            onTap: menu.onPressed == null ? null
                : () => widget.onClose(menu.onPressed!)),
      ]),
    ];
  }

  Widget _toggle(TToggleMenu menu) => _MoreRow(label: menu.child,
    trailing: _GlassSwitch(value: menu.value),
    onTap: menu.onChanged == null ? null : () {
      menu.onChanged!(!menu.value);
      _reloadSoon();
    });

  static String _text(Widget child) => child is Text ? child.data ?? '' : '';

  TextStyle get _label => TextStyle(fontSize: 12, color: macStyle(context)?.secondary ??
      (ZhidieColors.isDark(context) ? ZhidieColors.darkSecondary : const Color(0xE0FFFFFF)));

  Widget _title(String text) => Padding(
    padding: const EdgeInsets.only(top: 14, bottom: 8),
    child: Text(text, style: _label));

  static Widget _chips(List<Widget> chips) =>
      Wrap(spacing: 6, runSpacing: 6, children: chips);

  Widget _list(List<Widget> rows) => rows.isEmpty
      ? const SizedBox.shrink()
      : Container(
          margin: const EdgeInsets.only(top: 14),
          decoration: macStyle(context)?.group ?? BoxDecoration(color: ZhidieColors.isDark(context)
              ? ZhidieColors.darkInput.withOpacity(.62) : const Color(0x2913243F),
            borderRadius: BorderRadius.circular(16),
            border: Border.all(color: ZhidieColors.isDark(context)
                ? ZhidieColors.darkBorder : const Color(0x40FFFFFF), width: .8)),
          child: Column(children: [
            for (var i = 0; i < rows.length; i++) ...[
              if (i > 0) Container(height: 1, color: macStyle(context)?.line ??
                  (ZhidieColors.isDark(context) ? ZhidieColors.darkDivider : const Color(0x1AFFFFFF))),
              rows[i],
            ],
          ]),
        );
}

class _MoreRow extends StatefulWidget {
  final Widget label;
  final Widget? trailing;
  final bool arrow;
  final bool danger;
  final VoidCallback? onTap;
  const _MoreRow({required this.label, this.trailing, this.arrow = false,
    this.danger = false, required this.onTap});

  @override
  State<_MoreRow> createState() => _MoreRowState();
}

class _MoreRowState extends State<_MoreRow> {
  bool _hover = false;

  @override
  Widget build(BuildContext context) {
    final enabled = widget.onTap != null;
    final dark = ZhidieColors.isDark(context);
    final mac = macStyle(context);
    return MouseRegion(
      cursor: enabled ? SystemMouseCursors.click : MouseCursor.defer,
      onEnter: (_) => setState(() => _hover = true),
      onExit: (_) => setState(() => _hover = false),
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTap: widget.onTap,
        child: Opacity(opacity: enabled ? 1 : .45, child: Container(
          constraints: const BoxConstraints(minHeight: 38),
          padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
          color: _hover && enabled
              ? mac?.hover ?? (dark ? ZhidieColors.darkHover : const Color(0x14FFFFFF))
              : Colors.transparent,
          child: Row(children: [
            Expanded(child: DefaultTextStyle.merge(
              style: TextStyle(fontSize: 12.5, color: mac != null
                  ? (widget.danger ? mac.danger : mac.text) : dark
                  ? (widget.danger ? ZhidieColors.darkDanger : ZhidieColors.darkText)
                  : (widget.danger ? const Color(0xFFFFC2CB) : Colors.white)),
              maxLines: 2, overflow: TextOverflow.ellipsis,
              child: widget.label)),
            if (widget.trailing != null) ...[
              const SizedBox(width: 8),
              widget.trailing!,
            ],
            if (widget.arrow)
              Icon(Icons.chevron_right_rounded, size: 18,
                color: mac?.secondary ?? (dark ? ZhidieColors.darkMuted : const Color(0x99FFFFFF))),
          ]),
        )),
      ),
    );
  }
}

class _GlassSwitch extends StatelessWidget {
  final bool value;
  const _GlassSwitch({required this.value});

  @override
  Widget build(BuildContext context) {
    final mac = macStyle(context);
    return AnimatedContainer(
    duration: const Duration(milliseconds: 160),
    width: 34, height: 20,
    padding: const EdgeInsets.all(2),
    alignment: value ? Alignment.centerRight : Alignment.centerLeft,
    decoration: BoxDecoration(
      borderRadius: BorderRadius.circular(10),
      color: mac != null
          ? (value ? mac.primary : mac.line)
          : ZhidieColors.isDark(context)
          ? (value ? ZhidieColors.darkAccent : ZhidieColors.darkMuted.withOpacity(.25))
          : value ? null : const Color(0x4D000A1E),
      gradient: value && mac == null && !ZhidieColors.isDark(context) ? const LinearGradient(
        colors: [Color(0xF22E8B7A), Color(0xF21D6F7C)]) : null,
      border: Border.all(color: ZhidieColors.isDark(context)
          ? ZhidieColors.darkBorder : const Color(0x33FFFFFF), width: .8)),
    child: Container(width: 16, height: 16, decoration: BoxDecoration(
      shape: BoxShape.circle,
      color: mac != null ? Colors.white : ZhidieColors.isDark(context)
          ? (value ? ZhidieColors.darkOnAccent : ZhidieColors.darkCard)
          : value ? Colors.white : const Color(0xCCFFFFFF),
      boxShadow: const [BoxShadow(color: Color(0x4D000000), blurRadius: 3,
        offset: Offset(0, 1))])),
    );
  }
}

class _GlassChip extends StatefulWidget {
  final String label;
  final bool selected;
  final VoidCallback? onTap;
  const _GlassChip({required this.label, required this.selected,
    required this.onTap});

  @override
  State<_GlassChip> createState() => _GlassChipState();
}

class _GlassChipState extends State<_GlassChip> {
  bool _hover = false;

  @override
  Widget build(BuildContext context) {
    final enabled = widget.onTap != null;
    final selected = widget.selected;
    final dark = ZhidieColors.isDark(context);
    final mac = macStyle(context);
    return MouseRegion(
      cursor: enabled ? SystemMouseCursors.click : MouseCursor.defer,
      onEnter: (_) => setState(() => _hover = true),
      onExit: (_) => setState(() => _hover = false),
      child: GestureDetector(
        onTap: widget.onTap,
        child: Opacity(opacity: enabled ? 1 : .45, child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 5),
          decoration: BoxDecoration(
            borderRadius: mac == null ? BorderRadius.circular(12) : ZhidieMacStyle.controlRadius,
            color: mac != null ? (selected ? mac.selection : _hover && enabled ? mac.hover : mac.field)
                : dark
                ? (selected ? ZhidieColors.darkSelected
                    : _hover && enabled ? ZhidieColors.darkCard : ZhidieColors.darkInput)
                : selected ? const Color(0xEBFFFFFF)
                : _hover && enabled ? const Color(0x4D13243F)
                : const Color(0x3813243F),
            border: Border.all(color: mac != null ? mac.line : dark
                ? (selected ? ZhidieColors.darkAccent : ZhidieColors.darkBorder)
                : const Color(0x59FFFFFF), width: .8)),
          child: Text(widget.label, style: TextStyle(fontSize: 11.5,
            fontWeight: selected ? FontWeight.w600 : FontWeight.w400,
            color: mac != null ? mac.text : dark ? (selected ? ZhidieColors.darkText : ZhidieColors.darkSecondary)
                : selected ? const Color(0xFF13243F) : Colors.white,
            shadows: selected || mac != null ? const [] : zhidieGlassTextShadow)),
        )),
      ),
    );
  }
}

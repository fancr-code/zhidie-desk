import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:window_manager/window_manager.dart';

import '../common.dart' show isWeb, isWindows, showToast;
import '../models/platform_model.dart';
import 'zhidie_dialog_style.dart';
import 'zhidie_glass.dart';
import 'zhidie_theme.dart';

bool get _supported => !isWeb && isWindows && !bind.isIncomingOnly();

const _failureText = '下载或校验失败，请稍后重试';
const _checkFailure = '检查更新失败，请检查网络后重试';
const _readFailure = '无法读取更新状态，请重试';
const _installerRunning = '安装程序仍在运行，请等它结束或关闭后再试';
const _pollInterval = Duration(milliseconds: 1500);
final _updates = _UpdateController();

String zhidieUpdateVersionLabel(String version, String build) {
  final versionLabel = version.isEmpty || version.startsWith('v')
      ? version
      : 'v$version';
  if (build.isEmpty || build == '0') {
    return versionLabel.isEmpty ? '未知' : versionLabel;
  }
  return versionLabel.isEmpty ? '第 $build 版' : '$versionLabel（第 $build 版）';
}

String zhidieUpdateOfferTitle(String version, String build) =>
    '发现新版本 ${zhidieUpdateVersionLabel(version, build)}';

class _UpdateStatus {
  final String state, currentBuild, build, version, notes, error, path, note;
  final String? failedOp;
  final String currentVersion;
  final int sizeBytes, received, total;
  final bool skipped, autoCheck, portable;

  _UpdateStatus(Map<String, dynamic> json, this.currentVersion)
      : state = json['state'] as String,
        currentBuild = '${json['current_build'] ?? ''}',
        build = '${json['build'] ?? ''}',
        version = json['version'] as String? ?? '',
        notes = json['notes'] as String? ?? '',
        error = json['error'] as String? ?? '',
        failedOp = json['failed_op'] as String?,
        path = json['path'] as String? ?? '',
        note = json['note'] as String? ?? '',
        sizeBytes = (json['size_bytes'] as num? ?? 0).toInt(),
        received = (json['received'] as num? ?? 0).toInt(),
        total = (json['total'] as num? ?? 0).toInt(),
        skipped = json['skipped'] as bool? ?? false,
        autoCheck = json['auto_check'] as bool? ?? true,
        portable = json['portable'] as bool? ?? false;

  double? get progress =>
      total > 0 ? (received / total).clamp(0.0, 1.0).toDouble() : null;
  String get downloadText =>
      progress == null ? '正在下载…' : '正在下载 ${(progress! * 100).floor()}%';
  String get versionKey => '$build/$version';
  String get currentVersionLabel =>
      zhidieUpdateVersionLabel(currentVersion, currentBuild);
  String get offerVersionLabel => zhidieUpdateVersionLabel(version, build);
  bool get inProgress =>
      ['downloading', 'verifying', 'installing'].contains(state);
  bool get unreadable => state == 'unreadable';
  bool get failed => state == 'failed' || unreadable;
  String failureText([String? actionError]) {
    if (unreadable) return _readFailure;
    if (failedOp == 'check') return _checkFailure;
    if (actionError == _installerRunning || error == _installerRunning) {
      return _installerRunning;
    }
    return _failureText;
  }
  String get idleText => skipped ? '已跳过此版本' :
      failedOp == null || (failedOp == '' && error.isEmpty && build == '0')
          ? '已是最新版本'
          : '暂时无法确认是否有新版本，请稍后重试';
}

/// Per version, a new release pops the update dialog once. While the main
/// window is out of sight it gets one tray notice instead, and the dialog
/// waits until the window is back.
class ZhidieUpdatePrompt {
  final _noticed = <String>{};
  final _shown = <String>{};

  /// 'dialog', 'notice' or null for nothing to do.
  String? next(String version, {required bool visible}) {
    if (_shown.contains(version)) return null;
    if (visible) {
      _shown.add(version);
      return 'dialog';
    }
    return _noticed.add(version) ? 'notice' : null;
  }

  void shown(String version) => _shown.add(version);
}

class _UpdateController extends ChangeNotifier {
  _UpdateStatus? status;
  Timer? _timer;
  Future<void>? _refreshing;
  Future<String>? _currentVersion;
  bool _dialogOpen = false;
  final prompt = ZhidieUpdatePrompt();

  bool get hint => status?.state == 'available' && !status!.skipped;

  void start() {
    if (!_supported || _timer != null) return;
    _schedule();
    unawaited(refresh());
  }

  void stopIfUnused() {
    if (hasListeners || _dialogOpen) return;
    _timer?.cancel();
    _timer = null;
  }

  void _schedule() {
    _timer?.cancel();
    _timer = Timer.periodic(
        _dialogOpen ? _pollInterval : const Duration(minutes: 1),
        (_) => unawaited(refresh()));
  }

  Future<void> refresh({bool afterAction = false}) async {
    if (afterAction) await _refreshing;
    await (_refreshing ??=
        _readStatus().whenComplete(() => _refreshing = null));
  }

  Future<void> check(BuildContext? context) async {
    if (!_supported) return;
    start();
    final error = await _call(() => bind.mainZhidieUpdateCheck());
    if (context != null && !context.mounted) return;
    if (error.isNotEmpty) {
      showToast(_checkFailure);
      return;
    }
    await refresh(afterAction: true);
    // The open dialog already polls and presents the result of a retry.
    while (!_dialogOpen && status?.state == 'checking') {
      await Future<void>.delayed(_pollInterval);
      if (context != null && !context.mounted) return;
      await refresh();
    }
    if (_dialogOpen || (context != null && !context.mounted)) return;
    final result = status;
    if (result == null) {
      showToast('检查更新失败，请稍后重试');
    } else if (result.failed) {
      showToast(result.failureText());
    } else if (result.state == 'idle') {
      showToast(result.idleText);
    } else if (context != null && context.mounted) {
      unawaited(open(context));
    }
  }

  Future<void> _readStatus() async {
    if (!_supported) return;
    try {
      final json = jsonDecode(await bind.mainZhidieUpdateStatus());
      final next = _UpdateStatus(
          json as Map<String, dynamic>, await (_currentVersion ??= _readCurrentVersion()));
      const states = [
        'disabled',
        'idle',
        'checking',
        'available',
        'downloading',
        'verifying',
        'ready',
        'installing',
        'failed'
      ];
      if (!states.contains(next.state)) throw const FormatException();
      status = next.state == 'disabled' ? null : next;
    } catch (_) {
      status = _UpdateStatus(const {'state': 'unreadable'}, '');
    }
    notifyListeners();
  }

  Future<String> _readCurrentVersion() async {
    try {
      return await bind.mainGetVersion();
    } catch (_) {
      return '';
    }
  }

  Future<void> open(BuildContext context) async {
    if (!_supported || status == null || _dialogOpen) return;
    if (status!.state == 'available') prompt.shown(status!.versionKey);
    _dialogOpen = true;
    _schedule();
    try {
      await showDialog<void>(
        context: context,
        barrierDismissible: false,
        barrierColor: zhidieDialogBarrierColor(Colors.black54),
        builder: (_) => const _UpdateDialog(),
      );
    } finally {
      _dialogOpen = false;
      _schedule();
    }
  }
}

Future<String> _call(FutureOr<String> Function() action) async {
  try {
    return await action();
  } catch (_) {
    return _failureText;
  }
}

class ZhidieUpdateSidebar extends StatefulWidget {
  final Widget child;
  const ZhidieUpdateSidebar({Key? key, required this.child}) : super(key: key);

  @override
  State<ZhidieUpdateSidebar> createState() => _UpdateSidebarState();
}

class _UpdateSidebarState extends State<ZhidieUpdateSidebar> {
  bool _prompting = false;

  @override
  void initState() {
    super.initState();
    _updates.start();
    _updates.addListener(_autoPrompt);
  }

  @override
  void dispose() {
    _updates.removeListener(_autoPrompt);
    _updates.stopIfUnused();
    super.dispose();
  }

  Future<void> _autoPrompt() async {
    final status = _updates.status;
    if (!_updates.hint || _updates._dialogOpen || _prompting || status == null) {
      return;
    }
    _prompting = true;
    try {
      // Minimized or hidden in the tray, a dialog would wait unseen.
      final visible = await windowManager.isVisible() &&
          !await windowManager.isMinimized();
      if (!mounted || !_updates.hint ||
          _updates.status?.versionKey != status.versionKey) {
        return;
      }
      switch (_updates.prompt.next(status.versionKey, visible: visible)) {
        case 'dialog':
          unawaited(_updates.open(context));
        case 'notice':
          bind.mainZhidieUpdateNotice(version: status.offerVersionLabel);
      }
    } catch (_) {
      // A window query failing only skips this round; the next refresh retries.
    } finally {
      _prompting = false;
    }
  }

  @override
  Widget build(BuildContext context) {
    if (!_supported) return widget.child;
    return AnimatedBuilder(
        animation: _updates,
        builder: (context, _) {
          final status = _updates.status;
          final label = _updates.hint
              ? zhidieUpdateOfferTitle(status!.version, status.build)
              : status?.state == 'downloading'
                  ? status!.downloadText.replaceFirst('正在下载', '正在下载新版本')
                  : status?.state == 'verifying'
                      ? '正在校验…'
                      : status?.state == 'installing'
                          ? '正在安装，客户端即将关闭…'
                          : status?.state == 'ready'
                              ? '新版本已下载 · ${status!.offerVersionLabel}'
                              : status?.state == 'failed'
                                  ? '更新失败'
                                  : status?.unreadable == true ? _readFailure : null;
          return Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                if (label != null)
                  Padding(
                    padding: const EdgeInsets.only(bottom: 6),
                    child: ZhidieFrost(
                        radius: 12,
                        child: Material(
                          type: MaterialType.transparency,
                          child: InkWell(
                            borderRadius: BorderRadius.circular(12),
                            onTap: status?.unreadable == true
                                ? () => _updates.refresh(afterAction: true)
                                : () => _updates.open(context),
                            child: Padding(
                                padding: const EdgeInsets.all(10),
                                child: Text(label,
                                    maxLines: 2,
                                    overflow: TextOverflow.ellipsis,
                                    style: TextStyle(
                                        fontSize: 12,
                                        color: ZhidieColors.accent(context)))),
                          ),
                        )),
                  ),
                Stack(children: [
                  widget.child,
                  if (_updates.hint)
                    Positioned(
                        top: 8,
                        right: 8,
                        child: Container(
                            width: 6,
                            height: 6,
                            decoration: const BoxDecoration(
                                color: ZhidieColors.danger,
                                shape: BoxShape.circle))),
                ]),
              ]);
        });
  }
}

class ZhidieUpdateSettings extends StatefulWidget {
  const ZhidieUpdateSettings({Key? key}) : super(key: key);

  @override
  State<ZhidieUpdateSettings> createState() => _UpdateSettingsState();
}

class _UpdateSettingsState extends State<ZhidieUpdateSettings> {
  bool _checking = false;
  bool _savingAuto = false;

  @override
  void initState() {
    super.initState();
    _updates.start();
  }

  Future<void> _check() async {
    setState(() => _checking = true);
    try {
      await _updates.check(context);
    } finally {
      if (mounted) setState(() => _checking = false);
    }
  }

  Future<void> _setAuto(bool on) async {
    setState(() => _savingAuto = true);
    final error = await _call(() => bind.mainZhidieUpdateSetAuto(on: on));
    await _updates.refresh(afterAction: true);
    if (!mounted) return;
    setState(() => _savingAuto = false);
    if (error.isNotEmpty) showToast(error);
  }

  @override
  Widget build(BuildContext context) {
    if (!_supported) return const SizedBox.shrink();
    return AnimatedBuilder(
        animation: _updates,
        builder: (context, _) {
          final status = _updates.status;
          if (status == null) return const SizedBox.shrink();
          final checking = _checking;
          return Padding(
            padding: const EdgeInsets.fromLTRB(15, 4, 15, 4),
            child: Align(
              alignment: Alignment.centerLeft,
              child: ConstrainedBox(
                constraints: const BoxConstraints(maxWidth: 540),
                child: ZhidieFrost(
                    radius: 12,
                    child: Padding(
                      padding: const EdgeInsets.all(18),
                      child: Column(
                          crossAxisAlignment: CrossAxisAlignment.start,
                          children: [
                            const Text('软件更新',
                                style: TextStyle(
                                    fontSize: 15, fontWeight: FontWeight.w600)),
                            if (!status.unreadable) SwitchListTile.adaptive(
                              contentPadding: EdgeInsets.zero,
                              title: const Text('自动检查更新'),
                              activeColor: ZhidieColors.accent(context),
                              value: status.autoCheck,
                              onChanged: _savingAuto ? null : _setAuto,
                            ),
                            Row(children: [
                              Expanded(
                                  child: Text(status.unreadable ? _readFailure :
                                      '当前版本 ${status.currentVersionLabel}',
                                      style: TextStyle(
                                          color:
                                              ZhidieColors.subText(context)))),
                              OutlinedButton(
                                  onPressed: checking ? null : status.unreadable
                                      ? () => _updates.refresh(afterAction: true)
                                      : _check,
                                  child: Text(checking ? '正在检查…' :
                                      status.unreadable ? '重试' : '检查更新')),
                            ]),
                          ]),
                    )),
              ),
            ),
          );
        });
  }
}

class _UpdateDialog extends StatefulWidget {
  const _UpdateDialog();

  @override
  State<_UpdateDialog> createState() => _UpdateDialogState();
}

class _UpdateDialogState extends State<_UpdateDialog> {
  bool _busy = false;
  bool _installRequested = false;
  String _error = '';
  int _nullStatusReads = 0;
  _UpdateStatus? _status = _updates.status;

  @override
  void initState() {
    super.initState();
    _updates.addListener(_changed);
  }

  @override
  void dispose() {
    _updates.removeListener(_changed);
    super.dispose();
  }

  void _changed() {
    if (!mounted) return;
    final status = _updates.status;
    if (status == null) {
      if (++_nullStatusReads >= 3) _close();
    } else {
      _nullStatusReads = 0;
      setState(() => _status = status);
    }
  }

  void _close() {
    if (ModalRoute.of(context)?.isCurrent == true) Navigator.of(context).pop();
  }

  Future<void> _retry(_UpdateStatus status) async {
    if (!status.unreadable && (status.failedOp == 'install' ||
        status.failedOp == null || (_error.isNotEmpty && status.failedOp == ''))) {
      return _install();
    }
    setState(() {
      _busy = true;
      _error = '';
    });
    if (status.unreadable) {
      await _updates.refresh(afterAction: true);
    } else {
      await _updates.check(context);
    }
    if (!mounted) return;
    setState(() => _busy = false);
  }

  Future<void> _install() async {
    setState(() {
      _busy = true;
      _installRequested = true;
      _error = '';
    });
    final error = await _call(() => bind.mainZhidieUpdateInstall());
    await _updates.refresh(afterAction: true);
    if (!mounted) return;
    setState(() {
      _busy = false;
      _installRequested = false;
      _error = error;
    });
  }

  Future<void> _skip() async {
    setState(() => _busy = true);
    final error = await _call(() => bind.mainZhidieUpdateSkip());
    await _updates.refresh(afterAction: true);
    if (!mounted) return;
    if (error.isEmpty) {
      _close();
    } else {
      setState(() => _busy = false);
      showToast(error);
    }
  }

  Future<void> _openFolder() async {
    setState(() => _busy = true);
    final error = await _call(() => bind.mainZhidieUpdateOpenFolder());
    if (!mounted) return;
    setState(() => _busy = false);
    if (error.isNotEmpty) showToast(error);
  }

  @override
  Widget build(BuildContext context) {
    final status = _status;
    if (status == null) return const SizedBox.shrink();
    final failed = _error.isNotEmpty || status.failed;
    final ready = status.state == 'ready';
    final installing = status.state == 'installing';
    final progress = !failed && (status.inProgress || _installRequested);
    final title = failed
        ? '更新失败'
        : ready
            ? '新版本已下载 · ${status.offerVersionLabel}'
            : status.state == 'checking'
                ? '正在检查…'
                : status.state == 'idle'
                    ? status.idleText
                    : zhidieUpdateOfferTitle(status.version, status.build);
    final muted = TextStyle(color: ZhidieColors.subText(context), fontSize: 13);
    final List<Widget> content;
    final List<Widget> actions;
    if (failed) {
      content = [SelectableText(status.failureText(_error))];
      actions = [
        OutlinedButton(
            onPressed: _busy ? null : _close, child: const Text('关闭')),
        _primary('重试', _busy ? null : () => _retry(status)),
      ];
    } else if (ready) {
      content = [
        Tooltip(
            message: status.path,
            child: SelectionArea(
                child: Text(status.path,
                    maxLines: 2, overflow: TextOverflow.ellipsis)))
      ];
      actions = [
        if (status.portable)
          OutlinedButton(
              onPressed: _busy || status.path.isEmpty ? null : _openFolder,
              child: const Text('打开所在文件夹')),
        _primary('完成', _busy ? null : _close),
      ];
    } else if (progress) {
      content = [
        LinearProgressIndicator(
            value: status.state == 'downloading' ? status.progress : null,
            color: ZhidieColors.accent(context),
            backgroundColor: ZhidieColors.line(context)),
        const SizedBox(height: 14),
        Text(installing
            ? '正在安装，客户端即将关闭…'
            : status.state == 'verifying'
                ? '正在校验…'
                : _installRequested && status.state != 'downloading'
                    ? '正在下载…'
                    : status.downloadText),
        if (status.state == 'downloading' && status.note.isNotEmpty) ...[
          const SizedBox(height: 6),
          Text(status.note,
              style: const TextStyle(color: ZhidieColors.orange, fontSize: 13)),
        ],
      ];
      actions = [
        TextButton(
            onPressed: installing ? null : _close, child: const Text('后台下载'))
      ];
    } else if (status.state == 'available') {
      content = [
        Text(
            '当前 ${status.currentVersionLabel} · 大小 '
            '${(status.sizeBytes / (1024 * 1024)).toStringAsFixed(1)} MB',
            style: muted),
        const SizedBox(height: 16),
        ZhidieFrost(
            radius: 12,
            child: Padding(
              padding: const EdgeInsets.all(14),
              child: ConstrainedBox(
                  constraints: const BoxConstraints(maxHeight: 160),
                  child: SingleChildScrollView(
                      child: SelectableText(status.notes,
                          style: const TextStyle(fontSize: 14, height: 1.5)))),
            )),
        if (!status.portable) ...[
          const SizedBox(height: 12),
          Text('更新时客户端会关闭并自动重新打开', style: muted),
        ],
      ];
      actions = [
        TextButton(onPressed: _busy ? null : _skip, child: const Text('跳过此版本')),
        OutlinedButton(
            onPressed: _busy
                ? null
                : _close,
            child: const Text('稍后')),
        _primary('立即更新', _busy ? null : _install),
      ];
    } else {
      content = [
        if (status.state == 'checking')
          LinearProgressIndicator(color: ZhidieColors.accent(context))
      ];
      actions = [OutlinedButton(onPressed: _close, child: const Text('关闭'))];
    }
    return PopScope(
        canPop: !installing,
        child: zhidieDialogBlur(AlertDialog(
          scrollable: true,
          title: Row(children: [
            ZhidieDialogIcon(
                icon: failed
                    ? Icons.warning_amber_rounded
                    : ready
                        ? Icons.check_circle_outline
                        : Icons.system_update_alt,
                color: failed ? ZhidieColors.orange : null),
            const SizedBox(width: 12),
            Flexible(child: Text(title)),
          ]),
          content: SizedBox(
              width: 440,
              child: Column(
                  mainAxisSize: MainAxisSize.min,
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: content)),
          actions: actions,
        )));
  }
}

Widget _primary(String label, VoidCallback? onPressed) => Opacity(
      opacity: onPressed == null ? 0.45 : 1,
      child: DecoratedBox(
        decoration: BoxDecoration(
            borderRadius: BorderRadius.circular(10),
            gradient: const LinearGradient(
                colors: [ZhidieColors.teal, ZhidieColors.deepTeal])),
        child: ElevatedButton(
            onPressed: onPressed,
            style: ElevatedButton.styleFrom(
                elevation: 0,
                backgroundColor: Colors.transparent,
                disabledBackgroundColor: Colors.transparent,
                shadowColor: Colors.transparent,
                foregroundColor: Colors.white),
            child: Text(label)),
      ),
    );

/// The tray's "检查更新": same outcome as the settings button, reported in
/// the main window the tray just brought up.
Future<void> zhidieCheckUpdateFromTray(BuildContext? context) =>
    _updates.check(context);

import 'dart:async';

import 'package:flutter/material.dart';
import 'package:window_manager/window_manager.dart';

import '../common.dart'
    show CustomAlertDialog, gFFI, globalKey, isWeb, isWindows, windowOnTop;
import '../consts.dart' show kMainWindowId;
import '../models/platform_model.dart';
import '../utils/multi_window_manager.dart' show rustDeskWinManager;
import 'zhidie_dialog_style.dart' show ZhidieDialogIcon;
import 'zhidie_theme.dart';
import 'zhidie_update.dart' show zhidieCheckUpdateFromTray;

const _kHintShown = 'zhidie-tray-hint-shown';
bool _quitting = false;

bool get _trayBuild => isWindows && !isWeb && !bind.isIncomingOnly();

/// Handles `zhidie-tray/<action>` links the tray sends to the main window.
bool zhidieHandleTrayLink({List<String>? cmdArgs, Uri? uri, String? uriString}) {
  Uri? link;
  if (cmdArgs != null && cmdArgs.isNotEmpty) {
    link = Uri.tryParse(cmdArgs.first);
  } else {
    link = uri ?? (uriString == null ? null : Uri.tryParse(uriString));
  }
  if (link == null || link.authority != 'zhidie-tray' || !_trayBuild) return false;
  final coldStart = cmdArgs != null && cmdArgs.isNotEmpty;
  if (coldStart && !cmdArgs!.first.startsWith(bind.mainUriPrefixSync())) return false;
  final action = link.path.startsWith('/') ? link.path.substring(1) : link.path;
  // Cold-start handling hides the main window after handleUriLink returns.
  unawaited(Future<void>.delayed(Duration.zero, () async {
    if (coldStart) await WidgetsBinding.instance.endOfFrame;
    switch (action) {
      case 'quit':
        await _quit();
        break;
      case 'check-update':
        await windowOnTop(null);
        await zhidieCheckUpdateFromTray(globalKey.currentContext);
        break;
      default:
        await windowOnTop(null);
    }
  }));
  return true;
}

/// Closing the last window leaves the customer client in the tray instead of
/// quitting. The first time, a notification says where it went.
bool zhidieKeepRunningInTray() {
  if (!_trayBuild || _quitting) return false;
  final hint = bind.mainGetLocalOption(key: _kHintShown) != 'Y';
  try {
    if (!bind.mainZhidieKeepInTray(showHint: hint)) return false;
  } catch (_) {
    return false;
  }
  if (hint) unawaited(bind.mainSetLocalOption(key: _kHintShown, value: 'Y'));
  return true;
}

Future<void> _quit() async {
  if (_quitting) return;
  final sessions = rustDeskWinManager
      .getActiveWindows()
      .where((id) => id != kMainWindowId)
      .length;
  if (sessions > 0) {
    await windowOnTop(null);
    try {
      if (await _confirmQuit(sessions) != true) return;
    } catch (err) {
      debugPrint('zhidie tray: confirm quit: $err');
      return;
    }
  }
  _quitting = true;
  try {
    await rustDeskWinManager.closeAllSubWindows();
  } catch (err) {
    debugPrint('zhidie tray: close sub windows: $err');
  }
  await windowManager.setPreventClose(false);
  await windowManager.close();
}

Future<bool?> _confirmQuit(int sessions) =>
    gFFI.dialogManager.show<bool>((setState, close, context) {
      return CustomAlertDialog(
        title: Row(mainAxisSize: MainAxisSize.min, children: const [
          ZhidieDialogIcon(
              icon: Icons.warning_amber_rounded, color: ZhidieColors.orange),
          SizedBox(width: 12),
          Text('退出知迭'),
        ]),
        content: SizedBox(
            width: 340, child: Text('有 $sessions 个云电脑窗口正在连接，退出会全部断开')),
        actions: [
          OutlinedButton(onPressed: () => close(false), child: const Text('取消')),
          ElevatedButton(onPressed: () => close(true), child: const Text('退出')),
        ],
        onSubmit: () => close(true),
        onCancel: () => close(false),
      );
    }, tag: 'zhidie-tray-quit', forceGlobal: true);

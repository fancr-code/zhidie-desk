import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:window_manager/window_manager.dart';

import '../common.dart'
    show CustomAlertDialog, gFFI, globalKey, isWeb, windowOnTop;
import '../consts.dart' show kMainWindowId;
import '../models/platform_model.dart';
import '../utils/multi_window_manager.dart' show rustDeskWinManager;
import 'zhidie_platform.dart';
import 'zhidie_connect_link.dart' show zhidieShowConnectLinkWindow;
import 'zhidie_dialog_style.dart' show ZhidieDialogIcon;
import 'zhidie_theme.dart';
import 'zhidie_update.dart' show zhidieCheckUpdateFromTray;

const _kHintShown = 'zhidie-tray-hint-shown';
const _trayChannel = MethodChannel('zhidie/tray');
bool _quitting = false;

bool get _trayBuild => zhidieBrandedTray && !isWeb && !bind.isIncomingOnly();

bool zhidieHandleTrayLink({List<String>? cmdArgs, Uri? uri, String? uriString}) {
  Uri? link;
  if (cmdArgs != null && cmdArgs.isNotEmpty) {
    link = Uri.tryParse(cmdArgs.first);
  } else {
    link = uri ?? (uriString == null ? null : Uri.tryParse(uriString));
  }
  // Retired public tray links must not fall through to session URI handling.
  return link?.host == 'zhidie-tray';
}

void zhidieInitTrayChannel() {
  if (!_trayBuild) return;
  _trayChannel.setMethodCallHandler((call) async {
    final action = call.arguments;
    if (call.method == 'action' && action is String) _dispatchTrayAction(action);
  });
}

bool zhidieHandleTrayArgs(List<String> args) {
  if (args.isEmpty || args.first != '--zhidie-tray') return false;
  if (args.length > 1 && _trayBuild) {
    _dispatchTrayAction(args[1], coldStart: true);
  }
  return true;
}

void _dispatchTrayAction(String action, {bool coldStart = false}) {
  if (action != 'open' && action != 'quit' && action != 'check-update') return;
  // Cold-start handling hides the main window before the action brings it forward.
  unawaited(Future<void>.delayed(Duration.zero, () async {
    if (action == 'quit') {
      if (coldStart) await WidgetsBinding.instance.endOfFrame;
      await _quit();
      return;
    }
    await zhidieShowConnectLinkWindow(() => windowOnTop(null));
    if (action == 'check-update') {
      await zhidieCheckUpdateFromTray(globalKey.currentContext);
    }
  }));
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
            width: 340, child: Text('另有 $sessions 个窗口尚未关闭。退出将关闭所有窗口并断开相关连接。')),
        actions: [
          OutlinedButton(onPressed: () => close(false), child: const Text('取消')),
          ElevatedButton(onPressed: () => close(true), child: const Text('退出')),
        ],
        onSubmit: () => close(true),
        onCancel: () => close(false),
      );
    }, tag: 'zhidie-tray-quit', forceGlobal: true);

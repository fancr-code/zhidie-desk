import 'package:desktop_multi_window/desktop_multi_window.dart';
import 'package:flutter/material.dart';
import 'package:get/get.dart';

import '../common.dart';
import '../consts.dart';
import '../desktop/widgets/tabbar_widget.dart';
import '../models/platform_model.dart';
import 'zhidie_platform.dart';
import 'zhidie_dialog_style.dart';
import 'zhidie_theme.dart';

const kZhidieShowLogin = 'zhidie_show_login';
const kZhidieRelogin = 'zhidie_relogin';

Future<void> zhidieShowLogin({bool relogin = false}) async {
  if (!zhidieDesktopClient || bind.isIncomingOnly() || bind.isDisableAccount()) return;
  if (relogin) await gFFI.userModel.logOut();
  Get.find<DesktopTabController>().jumpToByKey(kTabLabelHomePage);
  await platformFFI.tryHandle({'name': kZhidieShowLogin});
  await windowOnTop(null);
}

bool zhidieShowConnectPrompt(SessionID sessionId, String type, String text,
    OverlayDialogManager dialogManager) {
  if (!zhidieDesktopClient || !type.contains('error')) return false;

  final relogin = text.startsWith('登录已过期：');
  final needsLogin = relogin || text.startsWith('直连失败：');
  if ((!needsLogin && !text.startsWith('无法直连：')) ||
      bind.isIncomingOnly() ||
      bind.isDisableAccount()) {
    return false;
  }
  final details = needsLogin ? '' : text.substring('无法直连：'.length).trim();
  final body = relogin
      ? '登录已过期，请重新登录。'
      : needsLogin
          ? '当前网络无法点对点直连。登录知迭账号后，即可使用加速线路连接云电脑。'
          : details.isNotEmpty
              ? details
              : '当前网络无法与对方设备点对点连接，请更换网络后重试。';

  void closeSession() {
    dialogManager.dismissAll();
    // Match msgBox's submit behavior for custom errors and port forwarding.
    if (!type.contains('custom') && desktopType != DesktopType.portForward) {
      closeConnection();
    }
  }

  Future<void> goToLogin() async {
    closeSession();
    try {
      await DesktopMultiWindow.invokeMethod(
          kMainWindowId, relogin ? kZhidieRelogin : kZhidieShowLogin, null);
    } catch (e) {
      debugPrint('Failed to open Zhidie login in the main window: $e');
    }
  }

  dialogManager.dismissAll();
  dialogManager.show(
    (setState, close, context) => CustomAlertDialog(
      title: Row(mainAxisSize: MainAxisSize.min, children: [
        ZhidieDialogIcon(
            icon: relogin ? Icons.lock_clock_outlined : Icons.wifi_off_outlined,
            color: needsLogin
                ? (ZhidieColors.isDark(context) ? ZhidieColors.darkWarning : const Color(0xFFC27A10))
                : ZhidieColors.subText(context)),
        const SizedBox(width: 12),
        Flexible(child: Text(relogin ? '登录已过期' : '无法直连对方设备')),
      ]),
      content: Text(body,
          style: TextStyle(
              fontSize: 14, height: 1.7, color: ZhidieColors.subText(context))),
      actions: [
        OutlinedButton(
            onPressed: closeSession, child: Text(needsLogin ? '关闭' : '知道了')),
        if (needsLogin)
          ElevatedButton(
              onPressed: goToLogin, child: Text(relogin ? '重新登录' : '去登录')),
      ],
      onSubmit: closeSession,
      onCancel: closeSession,
    ),
    tag: '$sessionId-zhidie-connect',
  );
  return true;
}

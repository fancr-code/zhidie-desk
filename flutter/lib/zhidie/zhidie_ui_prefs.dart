import 'package:desktop_multi_window/desktop_multi_window.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

import '../consts.dart' show kMainWindowId;
import '../main.dart' show kWindowId;
import '../models/platform_model.dart';
import '../utils/multi_window_manager.dart' show rustDeskWinManager;
import 'zhidie_platform.dart';
import 'zhidie_remote_layout.dart';

const _prefChanged = 'zhidie_pref_changed';

void _reloadPref(dynamic key) {
  if (key == kZhidieRemoteBarPinnedOption) {
    zhidieRemoteBarPinned.value =
        bind.mainGetLocalOption(key: kZhidieRemoteBarPinnedOption) == 'Y';
  }
}

bool zhidieHandleUiPref(MethodCall call) {
  if (call.method != _prefChanged) return false;
  final args = call.arguments;
  // Re-read the shared store so a delayed notification cannot restore an old value.
  if (args is Map) _reloadPref(args['key']);
  return true;
}

Future<void> zhidieSetUiPref(String key, String value) async {
  try {
    await bind.mainSetLocalOption(key: key, value: value);
    _reloadPref(key);
    if (!zhidieDesktopClient) return;
    final windows = [
      kMainWindowId,
      ...await rustDeskWinManager.getAllSubWindowIds(),
    ];
    await Future.wait(windows
        .where((id) => id != (kWindowId ?? kMainWindowId))
        .map((id) async {
      try {
        await DesktopMultiWindow.invokeMethod(
            id, _prefChanged, {'key': key, 'value': value});
      } catch (err) {
        debugPrint('zhidie UI pref: window $id: $err');
      }
    }));
  } catch (err) {
    debugPrint('zhidie UI pref: $key: $err');
  }
}

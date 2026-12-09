import 'dart:ffi';
import 'dart:io';

import 'package:ffi/ffi.dart';
import 'package:win32/win32.dart';

bool zhidieAgentProtocolRegistered() {
  if (!Platform.isWindows) return false;

  return using((arena) {
    // The open command, not just the class key: an empty leftover key must not count as installed.
    final path = r'Software\Classes\zhidie-agent\shell\open\command'.toNativeUtf16(allocator: arena);
    final key = arena<IntPtr>();
    for (final hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]) {
      if (RegOpenKeyEx(hive.toSigned(32), path, 0,
              REG_SAM_FLAGS.KEY_QUERY_VALUE, key) ==
          WIN32_ERROR.ERROR_SUCCESS) {
        RegCloseKey(key.value);
        return true;
      }
    }
    return false;
  });
}

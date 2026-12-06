import 'dart:ffi';
import 'dart:io';

import 'package:ffi/ffi.dart';
import 'package:win32/win32.dart';

bool? _elevated;

/// Whether this process runs elevated. Fails closed: if the token can't be
/// read, it reports elevated so drops still ask first.
bool zhidieProcessElevated() {
  if (!Platform.isWindows) return false;
  return _elevated ??= _readElevated();
}

bool _readElevated() {
  final token = calloc<IntPtr>();
  final elevation = calloc<Uint32>();
  final size = calloc<Uint32>();
  try {
    if (OpenProcessToken(GetCurrentProcess(), TOKEN_ACCESS_MASK.TOKEN_QUERY, token) == 0) return true;
    try {
      if (GetTokenInformation(token.value, TOKEN_INFORMATION_CLASS.TokenElevation,
              elevation, sizeOf<Uint32>(), size) == 0) {
        return true;
      }
      return elevation.value != 0;
    } finally {
      CloseHandle(token.value);
    }
  } finally {
    calloc.free(token);
    calloc.free(elevation);
    calloc.free(size);
  }
}

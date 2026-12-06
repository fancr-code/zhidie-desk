import 'dart:ffi';

import 'package:ffi/ffi.dart';

import '../generated_bridge.dart';

String callHostUpdate(String action) {
  final library = DynamicLibrary.open('librustdesk.dll');
  if (action.startsWith('install:')) {
    final install = library.lookupFunction<Uint8 Function(Pointer<Utf8>),
        int Function(Pointer<Utf8>)>('zhidie_host_update_confirm');
    final confirmation = action.substring('install:'.length).toNativeUtf8();
    try {
      return install(confirmation) == 1 ? '' : '安装更新需要 Windows 管理员授权';
    } finally {
      calloc.free(confirmation);
    }
  }
  final bind = RustdeskImpl(library);
  return switch (action) {
    'status' => bind.mainZhidieUpdateStatus(),
    'check' => bind.mainZhidieUpdateCheck(),
    _ => throw ArgumentError.value(action),
  };
}

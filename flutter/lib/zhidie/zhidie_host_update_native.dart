import 'dart:ffi';

import '../generated_bridge.dart';

String callHostUpdate(String action) {
  final bind = RustdeskImpl(DynamicLibrary.open('librustdesk.dll'));
  return switch (action) {
    'status' => bind.mainZhidieUpdateStatus(),
    'check' => bind.mainZhidieUpdateCheck(),
    'install' => bind.mainZhidieUpdateInstall(),
    _ => throw ArgumentError.value(action),
  };
}

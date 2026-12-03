import 'package:flutter/material.dart';
import 'package:get/get.dart';
import 'package:window_manager/window_manager.dart';

import '../common.dart';
import '../models/platform_model.dart';

Worker? zhidieWatchCustomerWindowSize() {
  if (!isWindows || bind.isIncomingOnly() || bind.isDisableAccount()) return null;
  zhidieEnsureCustomerWindowSize();
  return ever<String>(gFFI.userModel.userName,
      (_) => zhidieEnsureCustomerWindowSize());
}

Future<void> zhidieEnsureCustomerWindowSize() async {
  if (!isWindows || bind.isIncomingOnly() || bind.isDisableAccount() ||
      !gFFI.userModel.isLogin) return;
  const minimum = Size(860, 560);
  final size = await windowManager.getSize();
  await windowManager.setMinimumSize(minimum);
  if (size.width < minimum.width || size.height < minimum.height) {
    await windowManager.setSize(Size(
      size.width < minimum.width ? minimum.width : size.width,
      size.height < minimum.height ? minimum.height : size.height,
    ));
  }
}

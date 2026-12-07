import 'dart:async';

import 'package:flutter/widgets.dart';

final _devicePath = RegExp(r'^/([A-Za-z0-9_-]{1,64})/(vm|host)/([1-9][0-9]{0,18})$');

bool zhidieIsConnectLink(Uri uri) =>
    uri.scheme == 'zhidiedesk' && uri.authority == 'zhidie-connect';

({String id, String ref})? zhidieConnectTarget(Uri uri) {
  if (!zhidieIsConnectLink(uri) || uri.hasQuery || uri.hasFragment) return null;
  final match = _devicePath.firstMatch(uri.path);
  if (match == null || match.end != uri.path.length) return null;
  return (id: match[1]!, ref: '${match[2]}:${match[3]}');
}

Future<void> zhidieShowConnectLinkWindow(Future<void> Function() show) async {
  // A hidden Windows window cannot schedule frames until it is shown.
  await show();
  await WidgetsBinding.instance.endOfFrame;
}

Future<void> zhidieOpenConnectDevice<T extends Object>(
  String id, {
  required bool isLoggedIn,
  required T? Function(String) findDevice,
  required Future<void> Function() refreshAddressBook,
  required bool Function() isCurrentAccount,
  required Future<void> Function(T) connectDevice,
  required void Function(String) notify,
}) async {
  if (!isLoggedIn) {
    notify('请先登录员工账号');
    return;
  }
  var device = findDevice(id);
  if (device == null) {
    try {
      await refreshAddressBook().timeout(const Duration(seconds: 15));
    } on TimeoutException {
      if (isCurrentAccount()) notify('地址簿刷新超时，请重试');
      return;
    }
    if (!isCurrentAccount()) return;
    device = findDevice(id);
  }
  if (device == null) {
    notify('当前账号没有这台云电脑的权限');
    return;
  }
  await connectDevice(device);
}

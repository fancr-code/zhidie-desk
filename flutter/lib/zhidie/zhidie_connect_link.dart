import 'dart:async';
import 'dart:convert';

import 'package:crypto/crypto.dart' show sha256;
import 'package:flutter/widgets.dart';

final _devicePath =
    RegExp(r'^/([A-Za-z0-9_-]{1,64})(?:/(vm|host)/([1-9][0-9]{0,18}))?$');

bool zhidieIsConnectLink(Uri uri) =>
    uri.scheme == 'zhidiedesk' && uri.authority == 'zhidie-connect';

// Private to the remote window. A file window gets only a reference to this session.
String zhidieLinkLoginMethod({
  required String id,
  required String ref,
  required String api,
  required String accessToken,
  required bool retryVmGrant,
  required bool consent,
  String? debugPassword,
}) =>
    'zhidie-link:${jsonEncode({
      'id': id,
      'ref': ref,
      'api': api,
      'token_hash': sha256.convert(utf8.encode(accessToken)).bytes,
      'retry_vm_grant': retryVmGrant,
      'consent': consent,
      if (consent && debugPassword != null) 'debug_password': debugPassword,
    })}';

/// Two link forms, neither carrying a secret:
/// - `/<device>/<vm|host>/<slot>`: a support link from 客服台. `ref` is the slot the platform must
///   confirm the device belongs to.
/// - `/<device>`: the customer's own cloud PC, as 知迭智能体 opens it. `ref` is null and the link
///   does exactly what the 连接 button in the cloud PC list does.
({String id, String? ref})? zhidieConnectTarget(Uri uri) {
  if (!zhidieIsConnectLink(uri) || uri.hasQuery || uri.hasFragment) return null;
  final match = _devicePath.firstMatch(uri.path);
  if (match == null || match.end != uri.path.length) return null;
  return (
    id: match[1]!,
    ref: match[2] == null ? null : '${match[2]}:${match[3]}',
  );
}

Future<void> zhidieShowConnectLinkWindow(Future<void> Function() show) async {
  // A hidden Windows window cannot schedule frames until it is shown.
  await show();
  await WidgetsBinding.instance.endOfFrame;
}

/// [ownCloudPc] is true for a link without a slot. Such a link follows the cloud PC list's rules:
/// an expired cloud PC is not connected, and the customer is told why.
Future<void> zhidieOpenConnectDevice<T extends Object>(
  String id, {
  required bool isLoggedIn,
  required T? Function(String) findDevice,
  required Future<void> Function() refreshAddressBook,
  required bool Function() isCurrentAccount,
  required Future<void> Function(T) connectDevice,
  required void Function(String) notify,
  bool ownCloudPc = false,
  bool Function(T)? isExpired,
}) async {
  if (!isLoggedIn) {
    notify(ownCloudPc ? '请先在知迭云电脑里登录，再点一次' : '请先登录员工账号');
    return;
  }
  var device = findDevice(id);
  if (device == null) {
    try {
      await refreshAddressBook().timeout(const Duration(seconds: 15));
    } on TimeoutException {
      if (isCurrentAccount()) {
        notify(ownCloudPc ? '云电脑列表刷新超时，请重试' : '地址簿刷新超时，请重试');
      }
      return;
    }
    if (!isCurrentAccount()) return;
    device = findDevice(id);
  }
  if (device == null) {
    notify(ownCloudPc
        ? '当前登录的账号下没找到这台云电脑，请确认登录的是租用它的账号，或稍后重试'
        : '当前账号没有这台云电脑的权限');
    return;
  }
  if (ownCloudPc && (isExpired?.call(device) ?? false)) {
    notify('这台云电脑已到期，请联系客服续费');
    return;
  }
  await connectDevice(device);
}

final _devicePath = RegExp(r'^/([A-Za-z0-9_-]{1,64})$');

bool zhidieIsConnectLink(Uri uri) =>
    uri.scheme == 'zhidiedesk' && uri.authority == 'zhidie-connect';

String? zhidieConnectDeviceId(Uri uri) {
  if (!zhidieIsConnectLink(uri) || uri.hasQuery || uri.hasFragment) return null;
  final match = _devicePath.firstMatch(uri.path);
  if (match == null || match.end != uri.path.length) return null;
  return match.group(1);
}

Future<void> zhidieOpenConnectDevice<T extends Object>(
  String id, {
  required bool isLoggedIn,
  required T? Function(String) findDevice,
  required Future<void> Function(T) connectDevice,
  required void Function(String) notify,
}) async {
  if (!isLoggedIn) {
    notify('请先登录员工账号');
    return;
  }
  final device = findDevice(id);
  if (device == null) {
    notify('当前账号没有这台云电脑的权限');
    return;
  }
  await connectDevice(device);
}

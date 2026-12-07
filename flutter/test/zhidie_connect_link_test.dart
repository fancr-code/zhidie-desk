import 'package:flutter_hbb/zhidie/zhidie_connect_link.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  const prefix = 'zhidiedesk://zhidie-connect/';

  test('device ID is the only accepted link payload', () {
    for (final id in ['7', 'Dev_123-test', 'a' * 64]) {
      expect(zhidieConnectDeviceId(Uri.parse('$prefix$id')), id);
    }
    for (final link in [
      prefix,
      '$prefix${'a' * 65}',
      '${prefix}vm/extra',
      '${prefix}vm%2Fextra',
      '${prefix}vm%0A',
      '${prefix}vm?password=secret',
      '${prefix}vm#token',
      'https://zhidie-connect/vm',
      'zhidiedesk://zhidie-go/vm',
      'zhidiedesk://user@zhidie-connect/vm',
    ]) {
      expect(zhidieConnectDeviceId(Uri.parse(link)), isNull, reason: link);
    }
  });

  test('logged-out links ask for employee login before looking up the device',
      () async {
    final messages = <String>[];
    await zhidieOpenConnectDevice<String>(
      'vm',
      isLoggedIn: false,
      findDevice: (_) => fail('a logged-out link cannot look up the device'),
      connectDevice: (_) async => fail('a logged-out link cannot connect'),
      notify: messages.add,
    );
    expect(messages, ['请先登录员工账号']);
  });

  test('logged-in links connect only to a device in the cloud PC list',
      () async {
    final messages = <String>[];
    final connections = <String>[];
    for (final id in ['unknown', 'listed']) {
      await zhidieOpenConnectDevice<String>(
        id,
        isLoggedIn: true,
        findDevice: (id) => id == 'listed' ? id : null,
        connectDevice: (device) async {
          connections.add(device);
        },
        notify: messages.add,
      );
    }
    expect(messages, ['当前账号没有这台云电脑的权限']);
    expect(connections, ['listed']);
  });
}

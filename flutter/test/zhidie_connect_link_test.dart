import 'dart:async';

import 'package:flutter/widgets.dart';
import 'package:flutter_hbb/zhidie/zhidie_connect_link.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  const prefix = 'zhidiedesk://zhidie-connect/';

  test('a support link requires both a device and its expected slot', () {
    for (final id in ['7', 'Dev_123-test', 'a' * 64]) {
      expect(zhidieConnectTarget(Uri.parse('$prefix$id/vm/123')),
          (id: id, ref: 'vm:123'));
    }
    expect(zhidieConnectTarget(Uri.parse('${prefix}7/host/456')),
        (id: '7', ref: 'host:456'));
    for (final link in [
      prefix,
      '${prefix}vm',
      '$prefix${'a' * 65}/vm/1',
      '${prefix}vm/extra',
      '${prefix}vm%2Fextra/vm/1',
      '${prefix}vm%0A/vm/1',
      '${prefix}vm/unknown/1',
      '${prefix}vm/vm/01',
      '${prefix}vm/vm/1?password=secret',
      '${prefix}vm/vm/1#token',
      'https://zhidie-connect/vm/vm/1',
      'zhidiedesk://zhidie-go/vm/vm/1',
      'zhidiedesk://user@zhidie-connect/vm/vm/1',
    ]) {
      expect(zhidieConnectTarget(Uri.parse(link)), isNull, reason: link);
    }
  });

  testWidgets('a support link shows a hidden window before waiting for a frame',
      (tester) async {
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
    addTearDown(() => tester.binding
        .handleAppLifecycleStateChanged(AppLifecycleState.resumed));
    expect(tester.binding.framesEnabled, isFalse);
    var shown = false;
    final ready = zhidieShowConnectLinkWindow(() async {
      shown = true;
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    });
    expect(shown, isTrue);
    await tester.pump();
    await ready;
  });

  test('logged-out links ask for employee login before looking up the device',
      () async {
    final messages = <String>[];
    await zhidieOpenConnectDevice<String>(
      'vm',
      isLoggedIn: false,
      findDevice: (_) => fail('a logged-out link cannot look up the device'),
      refreshAddressBook: () async => fail('a logged-out link cannot refresh'),
      isCurrentAccount: () => true,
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
        refreshAddressBook: () async {
          expect(id, 'unknown');
        },
        isCurrentAccount: () => true,
        connectDevice: (device) async {
          connections.add(device);
        },
        notify: messages.add,
      );
    }
    expect(messages, ['当前账号没有这台云电脑的权限']);
    expect(connections, ['listed']);
  });

  test('a support link connects after the pending refresh lists its device',
      () async {
    final refresh = Completer<void>();
    final messages = <String>[];
    final connections = <String>[];
    var listed = false;
    final open = zhidieOpenConnectDevice<String>(
      'vm',
      isLoggedIn: true,
      findDevice: (id) => listed ? id : null,
      refreshAddressBook: () => refresh.future,
      isCurrentAccount: () => true,
      connectDevice: (device) async => connections.add(device),
      notify: messages.add,
    );
    await Future<void>.delayed(Duration.zero);
    expect(messages, isEmpty);
    expect(connections, isEmpty);
    listed = true;
    refresh.complete();
    await open;
    expect(messages, isEmpty);
    expect(connections, ['vm']);
  });

  testWidgets('a stalled address book refresh reports a timeout',
      (tester) async {
    final refresh = Completer<void>();
    final messages = <String>[];
    final open = zhidieOpenConnectDevice<String>(
      'vm',
      isLoggedIn: true,
      findDevice: (_) => null,
      refreshAddressBook: () => refresh.future,
      isCurrentAccount: () => true,
      connectDevice: (_) async => fail('a timed-out link cannot connect'),
      notify: messages.add,
    );
    await tester.pump(const Duration(seconds: 14));
    expect(messages, isEmpty);
    await tester.pump(const Duration(seconds: 1));
    await open;
    expect(messages, ['地址簿刷新超时，请重试']);
    refresh.complete();
  });
}

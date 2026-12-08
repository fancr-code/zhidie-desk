import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/zhidie/zhidie_t3.dart';
import 'package:flutter_test/flutter_test.dart';

class _Binding extends Fake implements RustdeskImpl {
  bool lanEnabled = true;
  final states = <String, String>{};
  final requests = <(String, String)>[];

  @override
  bool isIncomingOnly({dynamic hint}) => false;

  @override
  bool isDisableAccount({dynamic hint}) => true;

  @override
  String mainGetOptionSync({required String key, dynamic hint}) =>
      key == 'zhidie-lan' && lanEnabled ? 'Y' : '';

  @override
  String mainZhidieT3Status({required String id, dynamic hint}) =>
      jsonEncode({'state': states[id] ?? 'idle'});

  @override
  String mainZhidieT3Start(
      {required String id, required String action, dynamic hint}) {
    requests.add((id, action));
    states[id] = 'queued';
    return '';
  }
}

Widget _page(List<ZhidieT3Device> devices) => MaterialApp(
      home: Scaffold(
        body: SingleChildScrollView(child: ZhidieT3Panel(devices: devices)),
      ),
    );

const _pollInterval = Duration(milliseconds: 1500);

void main() {
  late _Binding binding;

  setUp(() {
    binding = _Binding();
    platformFFI.setBindingForTesting(binding);
  });

  testWidgets('opening the page requests status once and refresh still works',
      (tester) async {
    await tester.pumpWidget(_page(const [
      ZhidieT3Device(id: 'online', name: 'Online', online: true),
    ]));
    expect(binding.requests, [('online', 'status')]);

    // Even an unknown status later in this visit must not trigger another job.
    binding.states['online'] = 'unknown';
    await tester.pump(_pollInterval);
    expect(binding.requests, [('online', 'status')]);

    final refresh = find.text('刷新状态');
    await tester.ensureVisible(refresh);
    await tester.tap(refresh);
    expect(binding.requests, [('online', 'status'), ('online', 'status')]);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('late online devices wait for LAN and skip busy or expired PCs',
      (tester) async {
    binding.lanEnabled = false;
    binding.states.addAll({'busy': 'running', 'late': 'unknown'});
    await tester.pumpWidget(_page(const []));
    List<ZhidieT3Device> devices(bool online) => [
          const ZhidieT3Device(id: 'busy', name: 'Busy', online: true),
          const ZhidieT3Device(id: 'offline', name: 'Offline', online: false),
          const ZhidieT3Device(
              id: 'expired', name: 'Expired', online: true, expired: true),
          ZhidieT3Device(id: 'late', name: 'Late', online: online),
        ];

    await tester.pumpWidget(_page(devices(false)));
    await tester.pump(_pollInterval);
    await tester.pumpWidget(_page(devices(true)));
    await tester.pump(_pollInterval);
    expect(binding.requests, isEmpty);

    binding.lanEnabled = true;
    await tester.pump(_pollInterval);
    await tester.pump(_pollInterval);
    expect(binding.requests, [('late', 'status')]);
    await tester.pumpWidget(const SizedBox.shrink());
  });
}

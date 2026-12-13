import 'dart:io';

import 'package:flutter_hbb/zhidie/zhidie_cloud_pc_page.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('cloud PCs with the same name show the end of their ID', () {
    expect(
        zhidieDistinctNames([
          (name: 'win1', id: '49124750'),
          (name: 'win1', id: '38040565'),
          (name: 'win3', id: '49865241'),
        ]),
        ['win1 · 4750', 'win1 · 0565', 'win3']);
  });

  test('同名且尾号相同的云电脑显示完整 ID', () {
    expect(zhidieDistinctNames([
      (name: 'win1', id: '49124750'),
      (name: 'win1', id: '38044750'),
      (name: 'win1', id: '49865241'),
    ]), ['win1 · 49124750', 'win1 · 38044750', 'win1 · 5241']);
  });

  // The panels that act on one cloud PC (privacy cleanup, servers, cloud agent) name it in their
  // switcher and in the delete confirmation, so they must get the distinct label, not the raw name.
  test('per-PC panels are given the distinct label', () {
    final source = File('lib/zhidie/zhidie_cloud_pc_page.dart').readAsStringSync();
    expect(RegExp(r'\(item\.peer\.id, item\.name\b').hasMatch(source), isFalse,
        reason: 'pass item.label (name plus ID tail when names repeat) to per-PC panels');
  });
}

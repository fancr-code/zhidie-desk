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
}

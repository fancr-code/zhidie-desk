import 'dart:ui';

import 'package:flutter_hbb/zhidie/zhidie_remote.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  // A maximized remote window dragged off its maximized state takes the saved
  // frame; a strip saved across monitors made it a thin bar.
  test('a strip-shaped saved remote frame restores to the default size', () {
    expect(zhidieRemoteRestoreSize(const Size(3140, 590)), const Size(1280, 720));
    expect(zhidieRemoteRestoreSize(const Size(300, 200)), const Size(1280, 720));
    expect(zhidieRemoteRestoreSize(const Size(974, 1159)), const Size(974, 1159));
    expect(zhidieRemoteRestoreSize(const Size(3440, 1440)), const Size(3440, 1440));
  });
}

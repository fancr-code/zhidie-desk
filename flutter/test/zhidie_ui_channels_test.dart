import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/zhidie/zhidie_remote_layout.dart';
import 'package:flutter_hbb/zhidie/zhidie_tray.dart';
import 'package:flutter_hbb/zhidie/zhidie_ui_prefs.dart';
import 'package:flutter_hbb/zhidie/zhidie_update.dart';
import 'package:flutter_test/flutter_test.dart';

class _Binding extends Fake implements RustdeskImpl {
  final options = <String, String>{};

  @override
  String mainGetLocalOption({required String key, dynamic hint}) =>
      options[key] ?? '';
}

void main() {
  final binding = _Binding();

  setUp(() {
    platformFFI.setBindingForTesting(binding);
    binding.options.clear();
  });

  test('UI preference notifications use the latest saved value', () {
    bool notify(String key, String value) => zhidieHandleUiPref(MethodCall(
        'zhidie_pref_changed', {'key': key, 'value': value}));

    binding.options[kZhidieRemoteBarPinnedOption] = 'Y';
    expect(notify(kZhidieRemoteBarPinnedOption, 'Y'), isTrue);
    expect(zhidieRemoteBarPinned.value, isTrue);

    binding.options[kZhidieRemoteBarPinnedOption] = 'N';
    expect(notify(kZhidieRemoteBarPinnedOption, 'Y'), isTrue);
    expect(zhidieRemoteBarPinned.value, isFalse);

    expect(notify('view-style', 'adaptive'), isTrue);
    expect(zhidieRemoteBarPinned.value, isFalse);
    expect(zhidieHandleUiPref(const MethodCall('other')), isFalse);
  });

  test('public tray URIs are consumed through every URI entry point', () {
    for (final action in ['open', 'quit', 'check-update', 'unknown']) {
      final link = 'zhidie://zhidie-tray/$action';
      expect(handleUriLink(uri: Uri.parse(link)), isTrue);
      expect(handleUriLink(uriString: link), isTrue);
      expect(handleUriLink(cmdArgs: [link]), isTrue);
    }
  });

  test('tray startup flag is only recognized as a command-line argument', () {
    expect(zhidieHandleTrayArgs(['--zhidie-tray']), isTrue);
    expect(zhidieHandleTrayArgs(['zhidie://zhidie-tray/quit']), isFalse);
    expect(zhidieHandleTrayArgs(['zhidie://--zhidie-tray/quit']), isFalse);
    expect(zhidieHandleTrayArgs([]), isFalse);
  });

  test('a new version pops the update dialog once', () {
    final prompt = ZhidieUpdatePrompt();
    expect(prompt.next('72/1.5.4', visible: true), 'dialog');
    expect(prompt.next('72/1.5.4', visible: true), isNull);
    expect(prompt.next('73/1.5.5', visible: true), 'dialog');
  });

  test('a hidden window gets one tray notice, then the dialog once shown', () {
    final prompt = ZhidieUpdatePrompt();
    expect(prompt.next('72/1.5.4', visible: false), 'notice');
    expect(prompt.next('72/1.5.4', visible: false), isNull);
    expect(prompt.next('72/1.5.4', visible: true), 'dialog');
    expect(prompt.next('72/1.5.4', visible: true), isNull);
  });
}

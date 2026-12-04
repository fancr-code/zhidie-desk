import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/zhidie/zhidie_assistance_credentials.dart';
import 'package:flutter_hbb/zhidie/zhidie_customer_privacy.dart';

void main() {
  test('分享设备码和允许使用的临时密码', () {
    for (final method in ['use-temporary-password', 'use-both-passwords']) {
      expect(zhidieHasTemporaryPassword(method, 'password'), isTrue);
      expect(zhidieAssistanceShareText(id: '123456789', temporaryPassword: 'abc123',
          verificationMethod: method, approveMode: 'password'),
          '设备码：123456789\n临时密码：abc123');
    }
  });

  test('点击确认或仅固定密码时隐藏临时密码且不分享到剪贴板', () {
    for (final modes in [
      ['use-both-passwords', 'click'],
      ['use-permanent-password', 'password'],
    ]) {
      expect(zhidieHasTemporaryPassword(modes[0], modes[1]), isFalse);
      expect(zhidieAssistanceShareText(id: '123456789', temporaryPassword: 'abc123',
          verificationMethod: modes[0], approveMode: modes[1]), '设备码：123456789');
    }
  });

  test('未登录允许身份验证，拒绝平台与地址簿请求', () {
    for (final path in ['/api/login', '/api/login-options']) {
      expect(zhidieAnonymousRequestAllowed(Uri.parse('https://example.com$path')), isTrue);
    }
    for (final path in ['/api/ab', '/api/ab/peers', '/api/currentUser',
        '/api/device-groups', '/zhidie/lan/join', '/zhidie/status']) {
      expect(zhidieAnonymousRequestAllowed(Uri.parse('https://example.com$path')), isFalse);
    }
  });
}

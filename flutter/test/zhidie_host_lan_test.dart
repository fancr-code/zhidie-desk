import 'package:flutter_hbb/zhidie/zhidie_host_lan.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('host LAN accepts the server-direct code or the whole install command', () {
    const code = 'Ab3_dEf-GhIjKlMnOpQrStUvWxYz0123456789abcde';
    expect(zhidieLanCodeFrom(code), code);
    expect(zhidieLanCodeFrom('  curl -fsSL https://dl.example.test/lan.sh | sudo sh -s -- $code\n'), code);
    expect(zhidieLanCodeFrom(''), isNull);
    expect(zhidieLanCodeFrom('curl -fsSL https://dl.example.test/lan.sh | sudo sh'), isNull);
  });

  test('a failed join asks for a new code instead of staying on connecting', () {
    expect(zhidieHostLanError('rejoin'), contains('新的接入码'));
    expect(zhidieHostLanError('LAN CLI exited with exit status: 1'), '局域网连接异常，请重试');
  });
}

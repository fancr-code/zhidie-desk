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
}

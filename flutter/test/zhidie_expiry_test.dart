import 'package:flutter_hbb/zhidie/zhidie_expiry.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  final now = DateTime(2026, 12, 2, 15, 30);

  test('no expiry tags', () {
    final e = parseZhidieExpiry(['办公', 'vip'], now: now);
    expect(e.state, ZhidieExpiryState.none);
    expect(e.dateText, isNull);
  });

  test('explicit expired tags', () {
    expect(parseZhidieExpiry(['已到期'], now: now).isExpired, isTrue);
    expect(parseZhidieExpiry([' Expired '], now: now).isExpired, isTrue);
  });

  test('date tag far away is active and shows the date', () {
    final e = parseZhidieExpiry(['到期:2027-01-15'], now: now);
    expect(e.state, ZhidieExpiryState.active);
    expect(e.dateText, '2027-01-15');
  });

  test('date tag within three days is expiring soon, the day itself included',
      () {
    expect(parseZhidieExpiry(['到期:2026-12-05'], now: now).state,
        ZhidieExpiryState.expiringSoon);
    expect(parseZhidieExpiry(['到期：2026-12-2'], now: now).state,
        ZhidieExpiryState.expiringSoon);
    expect(parseZhidieExpiry(['到期:2026-12-06'], now: now).state,
        ZhidieExpiryState.active);
  });

  test('a passed date is expired even without the expired tag', () {
    final e = parseZhidieExpiry(['到期:2026-12-01'], now: now);
    expect(e.isExpired, isTrue);
    expect(e.dateText, '2026-12-01');
  });

  test('the platform cutoff preserves grace through the last second', () {
    final cutoff = DateTime.utc(2026, 12, 3, 16);
    final tags = ['到期:2026-12-01', '访问截止:${cutoff.millisecondsSinceEpoch ~/ 1000}'];
    expect(parseZhidieExpiry(tags, now: cutoff.subtract(const Duration(seconds: 1))).isExpired, isFalse);
    expect(parseZhidieExpiry(tags, now: cutoff).isExpired, isTrue);
  });

  test('invalid dates are ignored', () {
    expect(parseZhidieExpiry(['到期:2026-02-30'], now: now).state,
        ZhidieExpiryState.none);
    expect(parseZhidieExpiry(['到期 2026-12-30'], now: now).state,
        ZhidieExpiryState.none);
  });
}

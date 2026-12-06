// Pure Dart on purpose: unit-tested without the FFI.

/// Rental expiry derived from address book tags written by the rental system:
/// - `已到期` or `expired`: the device is expired;
/// - `到期:YYYY-MM-DD` (a full-width colon is accepted too): the last valid day.
enum ZhidieExpiryState { none, active, expiringSoon, expired }

class ZhidieExpiry {
  final ZhidieExpiryState state;
  final DateTime? date;

  const ZhidieExpiry(this.state, this.date);

  bool get isExpired => state == ZhidieExpiryState.expired;
  bool get isExpiringSoon => state == ZhidieExpiryState.expiringSoon;

  /// `YYYY-MM-DD`, or null when no date tag was found.
  String? get dateText {
    final d = date;
    if (d == null) return null;
    final m = d.month.toString().padLeft(2, '0');
    final day = d.day.toString().padLeft(2, '0');
    return '${d.year.toString().padLeft(4, '0')}-$m-$day';
  }
}

const int kZhidieExpirySoonDays = 3;

final RegExp _expiryDateTag =
    RegExp(r'^到期\s*[:：]\s*(\d{4})-(\d{1,2})-(\d{1,2})$');

bool _isExpiredTag(String tag) =>
    tag == '已到期' || tag.toLowerCase() == 'expired';

DateTime? _parseDateTag(String tag) {
  final m = _expiryDateTag.firstMatch(tag);
  if (m == null) return null;
  final y = int.parse(m.group(1)!);
  final mo = int.parse(m.group(2)!);
  final d = int.parse(m.group(3)!);
  final date = DateTime(y, mo, d);
  // DateTime normalises out-of-range parts (e.g. 02-30), reject those.
  if (date.year != y || date.month != mo || date.day != d) return null;
  return date;
}

ZhidieExpiry parseZhidieExpiry(Iterable<dynamic> tags,
    {DateTime? now, int soonDays = kZhidieExpirySoonDays}) {
  var expiredTag = false;
  DateTime? date;
  int? until;
  for (final raw in tags) {
    if (raw == null) continue;
    final tag = raw.toString().trim();
    if (tag.isEmpty) continue;
    if (_isExpiredTag(tag)) {
      expiredTag = true;
      continue;
    }
    if (tag.startsWith('访问截止:')) {
      until = int.tryParse(tag.substring('访问截止:'.length));
      continue;
    }
    final d = _parseDateTag(tag);
    if (d != null && (date == null || d.isAfter(date))) {
      date = d;
    }
  }
  if (expiredTag) return ZhidieExpiry(ZhidieExpiryState.expired, date);
  final n = now ?? DateTime.now();
  if (until != null && until > 0) {
    final secondsLeft = until - n.millisecondsSinceEpoch / 1000;
    final state = secondsLeft <= 0
        ? ZhidieExpiryState.expired
        : secondsLeft <= soonDays * Duration.secondsPerDay
            ? ZhidieExpiryState.expiringSoon
            : ZhidieExpiryState.active;
    return ZhidieExpiry(state, date);
  }
  if (date == null) return const ZhidieExpiry(ZhidieExpiryState.none, null);
  final today = DateTime(n.year, n.month, n.day);
  // Count calendar days in UTC so a DST shift cannot change the result.
  final daysLeft = DateTime.utc(date.year, date.month, date.day)
      .difference(DateTime.utc(today.year, today.month, today.day))
      .inDays;
  if (daysLeft < 0) return ZhidieExpiry(ZhidieExpiryState.expired, date);
  if (daysLeft <= soonDays) {
    return ZhidieExpiry(ZhidieExpiryState.expiringSoon, date);
  }
  return ZhidieExpiry(ZhidieExpiryState.active, date);
}

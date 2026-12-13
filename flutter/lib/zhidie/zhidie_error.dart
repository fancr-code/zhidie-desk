// Never include the response or the exception in customer-facing text.
String zhidieError(Object? error, {required String fallback}) {
  final text = error.toString().trim().toLowerCase();
  if (text.contains('timeout') || text.contains('timed out') ||
      text.contains('超时')) return '连接超时，请检查网络后重试';
  if (text.contains('socketexception') || text.contains('network') ||
      text.contains('connection refused') || text.contains('connection reset') ||
      text.contains('host lookup') || text.contains('网络错误')) {
    return '网络连接失败，请检查网络后重试';
  }
  return switch (text) {
    '请先登录' => '请先登录',
    '此账号尚未开通' => '此账号尚未开通，请联系客服',
    'unauthorized' || 'not logged in' || 'token expired' || 'invalid token' ||
    'session expired' || '登录已过期' => '登录已失效，请重新登录',
    'forbidden' || 'access denied' || 'permission denied' || '无权限' =>
      '当前账号没有操作权限，请确认账号或联系客服',
    'offline' || 'device offline' || 'peer offline' => '设备已离线，请等设备上线后重试',
    'lease expired' || '租约已到期' => '云电脑已到期，请联系客服续费',
    _ => fallback,
  };
}

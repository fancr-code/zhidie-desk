import '../models/platform_model.dart';
import 'zhidie_platform.dart';

bool zhidieAnonymousRequestAllowed(Uri url) {
  final path = url.path;
  final api = path.indexOf('/api/');
  final auth = api >= 0 ? path.substring(api + 5) : '';
  return !path.contains('/zhidie/') &&
      (api < 0 || auth == 'login' || auth == 'login-options');
}

void zhidieCheckCustomerRequest(Uri url) {
  if (!zhidieDesktopClient || bind.isIncomingOnly() || bind.isDisableAccount() ||
      bind.mainGetLocalOption(key: 'access_token').isNotEmpty) return;
  if (!zhidieAnonymousRequestAllowed(url)) {
    throw StateError('请先登录云电脑账号');
  }
}

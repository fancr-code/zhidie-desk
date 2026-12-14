import 'package:get/get.dart';

import '../desktop/widgets/tabbar_widget.dart';
import '../models/platform_model.dart';
import 'zhidie_platform.dart';

const kZhidieRemoteBarPinnedOption = 'zhidie-remote-bar-pinned';
const kZhidieRemoteBarSpace = 60.0;
final zhidieRemoteBarPinned =
    (bind.mainGetLocalOption(key: kZhidieRemoteBarPinnedOption) == 'Y').obs;

bool zhidieShowUpstreamTabs(DesktopTabType type) =>
    !zhidieDesktopClient || type != DesktopTabType.remoteScreen;

/// The customer main window never shows tabs; settings has its own 返回.
bool zhidieHideMainTabs(DesktopTabType type) =>
    zhidieDesktopClient && type == DesktopTabType.main && !bind.isIncomingOnly();

double zhidieRemoteTabBarHeight(double upstream) =>
    zhidieDesktopClient && Get.isRegistered<DesktopTabController>() &&
        Get.find<DesktopTabController>().tabType == DesktopTabType.remoteScreen
        ? (zhidieRemoteBarPinned.value ? kZhidieRemoteBarSpace : 0) : upstream;

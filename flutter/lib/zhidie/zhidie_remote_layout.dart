import 'package:get/get.dart';

import '../common.dart' show isWindows;
import '../desktop/widgets/tabbar_widget.dart';
import '../models/platform_model.dart';

const kZhidieRemoteBarPinnedOption = 'zhidie-remote-bar-pinned';
const kZhidieRemoteBarSpace = 60.0;
final zhidieRemoteBarPinned =
    (bind.mainGetLocalOption(key: kZhidieRemoteBarPinnedOption) == 'Y').obs;

bool zhidieShowUpstreamTabs(DesktopTabType type) =>
    !isWindows || type != DesktopTabType.remoteScreen;

/// The customer main window never shows tabs; settings has its own 返回.
bool zhidieHideMainTabs(DesktopTabType type) =>
    isWindows && type == DesktopTabType.main && !bind.isIncomingOnly();

double zhidieRemoteTabBarHeight(double upstream) =>
    isWindows && Get.isRegistered<DesktopTabController>() &&
        Get.find<DesktopTabController>().tabType == DesktopTabType.remoteScreen
        ? (zhidieRemoteBarPinned.value ? kZhidieRemoteBarSpace : 0) : upstream;

import 'package:get/get.dart';

import '../common.dart' show isWindows;
import '../desktop/widgets/tabbar_widget.dart';

bool zhidieShowUpstreamTabs(DesktopTabType type) =>
    !isWindows || type != DesktopTabType.remoteScreen;

double zhidieRemoteTabBarHeight(double upstream) =>
    isWindows && Get.isRegistered<DesktopTabController>() &&
        Get.find<DesktopTabController>().tabType == DesktopTabType.remoteScreen
        ? 0 : upstream;

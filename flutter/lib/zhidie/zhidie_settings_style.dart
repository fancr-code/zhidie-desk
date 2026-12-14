import 'package:flutter/material.dart';
import 'package:get/get.dart';

import '../common.dart' show translate;
import '../consts.dart' show kTabLabelSettingPage;
import '../desktop/widgets/tabbar_widget.dart' show DesktopTabController;
import 'zhidie_theme.dart';
import 'zhidie_shell.dart';
import 'zhidie_glass.dart';
import 'zhidie_remote_layout.dart' show zhidieHideMainTabs;

export 'zhidie_update.dart' show ZhidieUpdateSettings;

Color zhidieSettingsBackground(BuildContext context) => Colors.transparent;

Widget zhidieSettingsSidebar(BuildContext context, double width, Widget child) =>
    macStyle(context)?.sidePanel(child) ?? SizedBox(width: width, child: child);

Widget zhidieSettingsBackdrop(Widget child) => ZhidieBackdrop(child: child);

Widget zhidieSettingsPanel(BuildContext context, Widget child, String Function() title) {
  final mac = macStyle(context);
  if (mac != null) {
    return mac.section(Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Padding(padding: const EdgeInsets.fromLTRB(16, 10, 16, 0),
            child: Obx(() => Text(title(), style: Theme.of(context).textTheme.headlineSmall))),
        Expanded(child: child),
      ]), width: 556);
  }
  return ZhidieFrost(radius: 18,
  borderRadius: const BorderRadius.only(topLeft: Radius.circular(18)),
  child: Padding(padding: const EdgeInsets.fromLTRB(7, 3, 12, 0), child: child));
}

TextStyle zhidieSettingsTitleStyle(BuildContext context) => TextStyle(
      color: ZhidieColors.text(context),
      fontSize: 20,
      fontWeight: FontWeight.w600,
    );

const zhidieSettingsSectionTitleStyle = TextStyle(
  fontSize: 15,
  fontWeight: FontWeight.w600,
);

/// With the main window's tabs hidden, settings is left through this row.
Widget zhidieSettingsHeader(BuildContext context, Widget header) {
  if (!Get.isRegistered<DesktopTabController>()) return header;
  final tabs = Get.find<DesktopTabController>();
  if (!zhidieHideMainTabs(tabs.tabType)) return header;
  return Column(mainAxisSize: MainAxisSize.min, children: [
    Padding(
      padding: const EdgeInsets.fromLTRB(12, 6, 12, 0),
      child: ZhidieSidebarRow(
        leading: Icon(Icons.chevron_left_rounded,
            color: ZhidieColors.accent(context), size: 20),
        label: '返回',
        onTap: () => tabs.remove(tabs.state.value.tabs
            .indexWhere((tab) => tab.key == kTabLabelSettingPage)),
      ),
    ),
    if (macStyle(context) == null) header
    else Align(alignment: Alignment.centerLeft, child: Padding(
      padding: const EdgeInsets.fromLTRB(22, 16, 12, 6),
      child: Text(translate('Settings'), style: Theme.of(context).textTheme.bodySmall),
    )),
  ]);
}

Widget zhidieSettingsNavItem(
  BuildContext context, {
  required bool selected,
  required IconData icon,
  required String label,
  required VoidCallback onTap,
}) {
  return Padding(
    padding: const EdgeInsets.symmetric(horizontal: 12),
    child: ZhidieSidebarRow(
      selected: selected,
      leading: Icon(icon, color: ZhidieColors.accent(context), size: 20),
      label: label,
      onTap: onTap,
    ),
  );
}

class ZhidieSettingsCard extends StatelessWidget {
  final Widget child;
  const ZhidieSettingsCard({Key? key, required this.child}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    if (macStyle(context) != null) {
      return ZhidieFrost(radius: 10, child: child);
    }
    final radius = BorderRadius.circular(12);
    return Padding(
      padding: const EdgeInsets.all(4),
      child: ZhidieFrost(radius: 12, child: Card(
        margin: EdgeInsets.zero,
        elevation: 0,
        color: Colors.transparent,
        shape: RoundedRectangleBorder(borderRadius: radius),
        child: child,
      )),
    );
  }
}

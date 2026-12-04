import 'package:flutter/material.dart';

import 'zhidie_theme.dart';
import 'zhidie_shell.dart';
import 'zhidie_glass.dart';

export 'zhidie_update.dart' show ZhidieUpdateSettings;

Color zhidieSettingsBackground(BuildContext context) => Colors.transparent;

Widget zhidieSettingsBackdrop(Widget child) => ZhidieBackdrop(child: child);

Widget zhidieSettingsPanel(Widget child) => ZhidieFrost(radius: 18,
  borderRadius: const BorderRadius.only(topLeft: Radius.circular(18)),
  child: Padding(padding: const EdgeInsets.fromLTRB(7, 3, 12, 0), child: child));

TextStyle zhidieSettingsTitleStyle(BuildContext context) => TextStyle(
      color: ZhidieColors.text(context),
      fontSize: 20,
      fontWeight: FontWeight.w600,
    );

const zhidieSettingsSectionTitleStyle = TextStyle(
  fontSize: 15,
  fontWeight: FontWeight.w600,
);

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

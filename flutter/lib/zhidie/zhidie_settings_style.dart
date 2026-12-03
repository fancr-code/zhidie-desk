import 'package:flutter/material.dart';

import 'zhidie_theme.dart';
import 'zhidie_shell.dart';

Color zhidieSettingsBackground(BuildContext context) => ZhidieColors.page(context);

Widget zhidieSettingsPanel(Widget child) => Builder(builder: (context) => ClipRRect(
      borderRadius: const BorderRadius.only(topLeft: Radius.circular(14)),
      child: ColoredBox(
        color: ZhidieColors.line(context),
        child: Padding(
          padding: const EdgeInsets.only(top: 1, left: 1),
          child: ClipRRect(
            borderRadius: const BorderRadius.only(topLeft: Radius.circular(13)),
            child: ColoredBox(
              color: ZhidieColors.panel(context),
              child: Padding(
                padding: const EdgeInsets.fromLTRB(7, 3, 12, 0), child: child),
            ),
          ),
        ),
      ),
    ));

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
    return Container(
      margin: const EdgeInsets.all(4),
      decoration: BoxDecoration(
        color: ZhidieColors.card(context),
        borderRadius: radius,
        border: Border.all(color: ZhidieColors.line(context)),
        boxShadow: ZhidieColors.cardShadow(context),
      ),
      child: Card(
        margin: EdgeInsets.zero,
        elevation: 0,
        color: Colors.transparent,
        shape: RoundedRectangleBorder(borderRadius: radius),
        child: child,
      ),
    );
  }
}

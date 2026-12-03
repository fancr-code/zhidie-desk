import 'package:flutter/material.dart';

import 'zhidie_theme.dart';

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
  final accent = ZhidieColors.accent(context);
  final foreground = selected
      ? accent
      : ZhidieColors.text(context).withOpacity(0.7);
  final radius = BorderRadius.circular(10);
  return Padding(
    padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 2),
    child: Material(
      color: selected ? accent.withOpacity(0.1) : Colors.transparent,
      borderRadius: radius,
      child: InkWell(
        onTap: onTap,
        borderRadius: radius,
        hoverColor: accent.withOpacity(0.06),
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 12),
          child: Row(
            children: [
              Icon(icon, color: foreground, size: 20),
              const SizedBox(width: 10),
              Expanded(
                child: Text(
                  label,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    color: foreground,
                    fontSize: 15,
                    fontWeight: selected ? FontWeight.w600 : FontWeight.w400,
                  ),
                ),
              ),
            ],
          ),
        ),
      ),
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

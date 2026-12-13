import 'package:flutter/material.dart';

import 'zhidie_theme.dart';

Color zhidieToolbarForeground(BuildContext context, Color hint) =>
    hint == Colors.redAccent || hint == Colors.red || hint == ZhidieColors.danger
        ? ZhidieColors.destructive(context)
        : ZhidieColors.accent(context);

Color zhidieToolbarButtonBackground(BuildContext context, Color hint,
    {required bool hover, bool active = false}) =>
    zhidieToolbarForeground(context, hint)
        .withOpacity(active ? 0.15 : hover ? 0.10 : 0);

Widget zhidieToolbarIcon(BuildContext context, Color hint, Widget child) =>
    IconTheme.merge(
      data: IconThemeData(color: zhidieToolbarForeground(context, hint)),
      child: child,
    );

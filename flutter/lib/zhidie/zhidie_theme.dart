import 'package:flutter/material.dart';
import 'package:flutter_svg/flutter_svg.dart';

import '../common.dart';

class ZhidieColors {
  ZhidieColors._();

  static const Color indigo = Color(0xFF1B2F8F);
  static const Color indigoBright = Color(0xFF3D56C4);
  static const Color cyan = Color(0xFF1FB3CE);
  static const Color nightBlue = Color(0xFF0B1A3D);
  static const Color ink = Color(0xFF14244D);
  static const Color teal = Color(0xFF2E8B7A);
  static const Color tealLight = Color(0xFF7CC4B0);
  static const Color tealMist = Color(0xFFDCEFEA);
  static const Color orange = Color(0xFFE8890C);
  static const Color online = Color(0xFF2EAD6B);
  static const Color offline = Color(0xFF9AA3B5);

  static const Color lightBackground = Color(0xFFF2F5FA);
  static const Color darkSurface = Color(0xFF13234A);
  static const Color darkCard = Color(0xFF16284F);
  static const Color darkDialog = Color(0xFF0F1F45);
  static const Color darkInput = Color(0xFF1A2C57);

  static const LinearGradient brandGradient = LinearGradient(
    colors: [indigo, cyan],
    begin: Alignment.topLeft,
    end: Alignment.bottomRight,
  );

  static bool isDark(BuildContext context) =>
      Theme.of(context).brightness == Brightness.dark;

  static Color text(BuildContext context) =>
      isDark(context) ? Colors.white : ink;

  static Color subText(BuildContext context) =>
      isDark(context) ? Colors.white60 : ink.withOpacity(0.6);

  static Color card(BuildContext context) =>
      isDark(context) ? darkCard : Colors.white;

  static Color page(BuildContext context) =>
      isDark(context) ? nightBlue : lightBackground;

  static Color accent(BuildContext context) => isDark(context) ? cyan : indigo;

  static List<BoxShadow> cardShadow(BuildContext context) => [
        BoxShadow(
          color: isDark(context)
              ? Colors.black.withOpacity(0.35)
              : ink.withOpacity(0.08),
          blurRadius: 16,
          offset: const Offset(0, 4),
        ),
      ];
}

/// Brand overrides on top of upstream's themes; desktop only.
void applyZhidieTheme() {
  if (!isDesktop) return;
  MyTheme.lightTheme = _zhidieLightTheme(MyTheme.lightTheme);
  MyTheme.darkTheme = _zhidieDarkTheme(MyTheme.darkTheme);
}

OutlineInputBorder _focusedBorder(Color color) => OutlineInputBorder(
      borderRadius: BorderRadius.circular(8),
      borderSide: BorderSide(color: color, width: 1.5),
    );

ThemeData _zhidieLightTheme(ThemeData base) {
  return base.copyWith(
    primaryColor: ZhidieColors.indigo,
    colorScheme: base.colorScheme.copyWith(
      primary: ZhidieColors.indigo,
      secondary: ZhidieColors.cyan,
      // ignore: deprecated_member_use
      background: ZhidieColors.lightBackground,
    ),
    inputDecorationTheme: base.inputDecorationTheme.copyWith(
      focusedBorder: _focusedBorder(ZhidieColors.indigo),
    ),
    textSelectionTheme: TextSelectionThemeData(
      cursorColor: ZhidieColors.indigo,
      selectionColor: ZhidieColors.cyan.withOpacity(0.3),
      selectionHandleColor: ZhidieColors.indigo,
    ),
    progressIndicatorTheme:
        const ProgressIndicatorThemeData(color: ZhidieColors.cyan),
    elevatedButtonTheme: ElevatedButtonThemeData(
      style: ElevatedButton.styleFrom(
        backgroundColor: ZhidieColors.indigo,
        foregroundColor: Colors.white,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(8.0),
        ),
      ),
    ),
  );
}

ThemeData _zhidieDarkTheme(ThemeData base) {
  return base.copyWith(
    primaryColor: ZhidieColors.indigoBright,
    scaffoldBackgroundColor: ZhidieColors.nightBlue,
    dialogBackgroundColor: ZhidieColors.darkDialog,
    cardColor: ZhidieColors.darkCard,
    colorScheme: base.colorScheme.copyWith(
      primary: ZhidieColors.cyan,
      secondary: ZhidieColors.tealLight,
      // ignore: deprecated_member_use
      background: ZhidieColors.darkSurface,
    ),
    inputDecorationTheme: base.inputDecorationTheme.copyWith(
      fillColor: ZhidieColors.darkInput,
      focusedBorder: _focusedBorder(ZhidieColors.cyan),
    ),
    textSelectionTheme: TextSelectionThemeData(
      cursorColor: ZhidieColors.cyan,
      selectionColor: ZhidieColors.cyan.withOpacity(0.35),
      selectionHandleColor: ZhidieColors.cyan,
    ),
    progressIndicatorTheme:
        const ProgressIndicatorThemeData(color: ZhidieColors.cyan),
    elevatedButtonTheme: ElevatedButtonThemeData(
      style: ElevatedButton.styleFrom(
        backgroundColor: ZhidieColors.indigoBright,
        foregroundColor: Colors.white,
        disabledForegroundColor: Colors.white70,
        disabledBackgroundColor: Colors.white10,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(8.0),
        ),
      ),
    ),
  );
}

/// Round app logo, see flutter/assets/zhidie_logo.svg.
class ZhidieLogo extends StatelessWidget {
  final double size;
  const ZhidieLogo({Key? key, this.size = 72}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    return SvgPicture.asset(
      'assets/zhidie_logo.svg',
      width: size,
      height: size,
    );
  }
}

/// Logo + product name, used as the page header.
class ZhidieBrandTitle extends StatelessWidget {
  final double logoSize;
  final double fontSize;
  const ZhidieBrandTitle({Key? key, this.logoSize = 32, this.fontSize = 18})
      : super(key: key);

  @override
  Widget build(BuildContext context) {
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        ZhidieLogo(size: logoSize),
        const SizedBox(width: 10),
        Text(
          '知迭云电脑',
          style: TextStyle(
            fontSize: fontSize,
            fontWeight: FontWeight.w600,
            color: ZhidieColors.text(context),
          ),
        ),
      ],
    );
  }
}

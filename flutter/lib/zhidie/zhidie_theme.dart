import 'package:flutter/material.dart';
import 'package:flutter_svg/flutter_svg.dart';

import '../common.dart';
import '../desktop/widgets/tabbar_widget.dart' show DesktopTabType, TabbarTheme;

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
  static const Color danger = Color(0xFFC94D60);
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
  MyTheme.lightTheme = _zhidieTheme(MyTheme.lightTheme);
  MyTheme.darkTheme = _zhidieTheme(MyTheme.darkTheme);
}

TextTheme _typography(Color foreground, Color muted) {
  TextStyle style(double size, FontWeight weight, {Color? color}) => TextStyle(
        fontFamily: isWindows ? 'Microsoft YaHei UI' : null,
        fontFamilyFallback: const [
          'Microsoft YaHei',
          'PingFang SC',
          'Noto Sans CJK SC',
          'Segoe UI',
          'sans-serif',
        ],
        fontSize: size,
        fontWeight: weight,
        height: 1.4,
        letterSpacing: 0,
        color: color ?? foreground,
      );
  return TextTheme(
    displayLarge: style(36, FontWeight.w700),
    displayMedium: style(32, FontWeight.w700),
    displaySmall: style(28, FontWeight.w700),
    headlineLarge: style(28, FontWeight.w600),
    headlineMedium: style(24, FontWeight.w600),
    headlineSmall: style(22, FontWeight.w600),
    titleLarge: style(20, FontWeight.w600),
    titleMedium: style(16, FontWeight.w600),
    titleSmall: style(14, FontWeight.w600),
    bodyLarge: style(15, FontWeight.w400),
    bodyMedium: style(14, FontWeight.w400),
    bodySmall: style(12, FontWeight.w400, color: muted),
    labelLarge: style(14, FontWeight.w600).copyWith(height: 1.2),
    labelMedium: style(12, FontWeight.w500).copyWith(height: 1.2),
    labelSmall: style(11, FontWeight.w500).copyWith(height: 1.2),
  );
}

ThemeData _zhidieTheme(ThemeData base) {
  final dark = base.brightness == Brightness.dark;
  final accent = dark ? ZhidieColors.cyan : ZhidieColors.indigo;
  final button = dark ? ZhidieColors.indigoBright : ZhidieColors.indigo;
  final foreground = dark ? Colors.white : ZhidieColors.ink;
  final muted = dark ? Colors.white60 : ZhidieColors.ink.withOpacity(0.6);
  final surface = dark ? ZhidieColors.darkCard : Colors.white;
  final line = dark ? Colors.white12 : const Color(0xFFE0E6F0);
  final text = _typography(foreground, muted);
  final shape = RoundedRectangleBorder(borderRadius: BorderRadius.circular(10));
  const padding = EdgeInsets.symmetric(horizontal: 18, vertical: 8);
  const minimumSize = Size(64, 36);
  OutlineInputBorder border(Color color, [double width = 1]) =>
      OutlineInputBorder(
        borderRadius: BorderRadius.circular(10),
        borderSide: BorderSide(color: color, width: width),
      );
  return base.copyWith(
    extensions: [
      ...base.extensions.values.where((value) => value is! TabbarTheme),
      _zhidieTabbarTheme(dark),
    ],
    primaryColor: button,
    scaffoldBackgroundColor:
        dark ? ZhidieColors.nightBlue : ZhidieColors.lightBackground,
    canvasColor: surface,
    cardColor: surface,
    dialogBackgroundColor: dark ? ZhidieColors.darkDialog : Colors.white,
    hintColor: muted,
    dividerColor: line,
    textTheme: text,
    primaryTextTheme: _typography(Colors.white, Colors.white70),
    colorScheme: base.colorScheme.copyWith(
      primary: accent,
      onPrimary: dark ? ZhidieColors.nightBlue : Colors.white,
      secondary: dark ? ZhidieColors.tealLight : ZhidieColors.cyan,
      surface: surface,
      onSurface: foreground,
      outline: line,
      // ignore: deprecated_member_use
      background: dark ? ZhidieColors.darkSurface : ZhidieColors.lightBackground,
    ),
    inputDecorationTheme: base.inputDecorationTheme.copyWith(
      filled: true,
      isDense: true,
      fillColor: dark ? ZhidieColors.darkInput : const Color(0xFFF6F8FC),
      contentPadding: const EdgeInsets.symmetric(horizontal: 14, vertical: 12),
      labelStyle: text.bodyMedium?.copyWith(color: muted),
      hintStyle: text.bodyMedium?.copyWith(color: muted),
      helperStyle: text.bodySmall,
      errorStyle: text.bodySmall?.copyWith(color: base.colorScheme.error),
      border: border(line),
      enabledBorder: border(line),
      disabledBorder: border(line.withOpacity(0.5)),
      focusedBorder: border(accent, 1.5),
      errorBorder: border(base.colorScheme.error),
      focusedErrorBorder: border(base.colorScheme.error, 1.5),
    ),
    textSelectionTheme: TextSelectionThemeData(
      cursorColor: accent,
      selectionColor: ZhidieColors.cyan.withOpacity(0.3),
      selectionHandleColor: accent,
    ),
    progressIndicatorTheme:
        const ProgressIndicatorThemeData(color: ZhidieColors.cyan),
    elevatedButtonTheme: ElevatedButtonThemeData(
      style: ElevatedButton.styleFrom(
        backgroundColor: Colors.transparent,
        backgroundBuilder: zhidieGradientButtonLayer,
        foregroundColor: Colors.white,
        disabledForegroundColor: muted,
        disabledBackgroundColor: line,
        elevation: 0,
        textStyle: text.labelLarge,
        padding: padding,
        minimumSize: minimumSize,
        shape: shape,
      ),
    ),
    filledButtonTheme: FilledButtonThemeData(
      style: FilledButton.styleFrom(
        backgroundColor: Colors.transparent,
        backgroundBuilder: zhidieGradientButtonLayer,
        foregroundColor: Colors.white,
        disabledForegroundColor: muted,
        disabledBackgroundColor: line,
        textStyle: text.labelLarge,
        padding: padding,
        minimumSize: minimumSize,
        shape: shape,
      ),
    ),
    outlinedButtonTheme: OutlinedButtonThemeData(
      style: OutlinedButton.styleFrom(
        foregroundColor: accent,
        disabledForegroundColor: muted,
        side: BorderSide(color: line),
        textStyle: text.labelLarge,
        padding: padding,
        minimumSize: minimumSize,
        shape: shape,
      ),
    ),
    textButtonTheme: TextButtonThemeData(
      style: TextButton.styleFrom(
        foregroundColor: accent,
        disabledForegroundColor: muted,
        textStyle: text.labelLarge,
        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
        minimumSize: minimumSize,
        shape: shape,
      ),
    ),
    dialogTheme: base.dialogTheme.copyWith(
      backgroundColor: dark ? ZhidieColors.darkDialog : Colors.white,
      surfaceTintColor: Colors.transparent,
      elevation: 12,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(16),
        side: BorderSide(color: line),
      ),
      titleTextStyle: text.titleLarge?.copyWith(fontSize: 18),
      contentTextStyle: text.bodyMedium?.copyWith(color: muted),
    ),
    switchTheme: base.switchTheme.copyWith(
      thumbColor: MaterialStateProperty.resolveWith<Color?>((states) {
        if (states.contains(MaterialState.disabled)) return muted;
        return states.contains(MaterialState.selected) ? Colors.white : surface;
      }),
      trackColor: MaterialStateProperty.resolveWith<Color?>((states) {
        if (states.contains(MaterialState.disabled)) return line;
        return states.contains(MaterialState.selected)
            ? Color.lerp(ZhidieColors.indigo, ZhidieColors.cyan, 0.5)
            : muted.withOpacity(0.25);
      }),
    ),
    tooltipTheme: TooltipThemeData(
      waitDuration: const Duration(milliseconds: 500),
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
      textStyle: text.bodySmall?.copyWith(color: Colors.white),
      decoration: BoxDecoration(
        color: ZhidieColors.nightBlue,
        borderRadius: BorderRadius.circular(8),
        border: Border.all(color: Colors.white12),
      ),
    ),
    dividerTheme: DividerThemeData(color: line, thickness: 1),
    iconTheme: base.iconTheme.copyWith(color: muted, size: 20),
    menuBarTheme: MenuBarThemeData(
      style: MenuStyle(backgroundColor: MaterialStatePropertyAll(surface)),
    ),
    popupMenuTheme: base.popupMenuTheme.copyWith(
      color: surface,
      textStyle: text.bodyMedium,
      shape: shape.copyWith(side: BorderSide(color: line)),
      elevation: 8,
    ),
  );
}

TabbarTheme _zhidieTabbarTheme(bool dark) {
  final accent = dark ? ZhidieColors.cyan : MyTheme.accent;
  final muted = dark ? Colors.white60 : ZhidieColors.ink.withOpacity(0.6);
  return TabbarTheme(
    selectedTabIconColor: accent,
    unSelectedTabIconColor: muted,
    selectedTextColor: dark ? Colors.white : ZhidieColors.ink,
    unSelectedTextColor: muted,
    selectedIconColor: accent,
    unSelectedIconColor: muted,
    dividerColor: dark ? Colors.white12 : ZhidieColors.ink.withOpacity(0.08),
    hoverColor: accent.withOpacity(0.06),
    closeHoverColor: accent.withOpacity(0.12),
    selectedTabBackgroundColor: MyTheme.accent.withOpacity(0.1),
  );
}

bool zhidieUnifiedHeader(DesktopTabType tabType) =>
    isWindows && tabType == DesktopTabType.main;

Widget zhidieTitleBar(
        BuildContext context, DesktopTabType tabType, Widget child) =>
    isWindows &&
            tabType != DesktopTabType.cm &&
            tabType != DesktopTabType.install
        ? Material(color: ZhidieColors.card(context), child: child)
        : child;

const zhidieToolbarBorderRadius = BorderRadius.all(Radius.circular(10));

Widget zhidieToolbarSurface(BuildContext context, Widget child) => Container(
      decoration: BoxDecoration(
        color: ZhidieColors.card(context),
        borderRadius: zhidieToolbarBorderRadius,
        boxShadow: ZhidieColors.cardShadow(context),
      ),
      child: Material(
        type: MaterialType.transparency,
        borderRadius: zhidieToolbarBorderRadius,
        clipBehavior: Clip.antiAlias,
        child: child,
      ),
    );

/// Primary buttons paint the brand gradient; a disabled button keeps its flat grey.
Widget zhidieGradientButtonLayer(
    BuildContext context, Set<MaterialState> states, Widget? child) {
  if (states.contains(MaterialState.disabled)) return child ?? const SizedBox();
  final hot = states.contains(MaterialState.hovered) ||
      states.contains(MaterialState.pressed);
  return DecoratedBox(
    decoration: BoxDecoration(
      borderRadius: BorderRadius.circular(10),
      gradient: LinearGradient(
        colors: [
          hot ? ZhidieColors.indigoBright : ZhidieColors.indigo,
          ZhidieColors.cyan,
        ],
        begin: Alignment.topLeft,
        end: Alignment.bottomRight,
      ),
    ),
    child: child,
  );
}

Widget zhidieMessageTitle(String title) => isDesktop
    ? Builder(
        builder: (context) => Text(title,
            style: Theme.of(context).dialogTheme.titleTextStyle),
      )
    : Text(title, style: const TextStyle(fontSize: 21));

class ZhidieQualityPanel extends StatelessWidget {
  final Widget child;
  const ZhidieQualityPanel({Key? key, required this.child}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    if (!isDesktop) {
      return Container(
        constraints: const BoxConstraints(maxWidth: 200),
        padding: const EdgeInsets.all(8),
        color: MyTheme.canvasColor.withAlpha(150),
        child: child,
      );
    }
    return Container(
      constraints: const BoxConstraints(maxWidth: 200),
      padding: const EdgeInsets.all(12),
      decoration: BoxDecoration(
        color: ZhidieColors.nightBlue.withOpacity(0.88),
        borderRadius: BorderRadius.circular(12),
        border: Border.all(color: Colors.white12),
      ),
      child: DefaultTextStyle(
        style: (Theme.of(context).textTheme.bodySmall ?? const TextStyle())
            .copyWith(color: Colors.white, fontSize: 12),
        child: child,
      ),
    );
  }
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

import 'package:flutter/material.dart';
import 'package:flutter_svg/flutter_svg.dart';

import '../common.dart';
import '../desktop/widgets/tabbar_widget.dart' show DesktopTabType, TabbarTheme;
import 'zhidie_platform.dart';
import 'zhidie_mac_style.dart';

export 'zhidie_mac_style.dart';

class ZhidieColors {
  ZhidieColors._();

  static const Color indigo = Color(0xFF1B2F8F);
  static const Color indigoBright = Color(0xFF3D56C4);
  static const Color cyan = Color(0xFF1FB3CE);
  static const Color nightBlue = Color(0xFF0F1C2E);
  static const Color ink = Color(0xFF13243F);
  static const Color teal = Color(0xFF2E8B7A);
  static const Color tealLight = Color(0xFF8ACDB9);
  static const Color deepTeal = Color(0xFF1D6F7C);
  static const Color muted = Color(0xFF5D7470);
  static const Color subtitle = Color(0xFF6B807C);
  static const Color onlineText = Color(0xFF1F7A55);
  static const Color onlineFill = Color(0xFFE2F4EC);
  static const Color onlineBorder = Color(0xFFC8EADB);
  static const Color panelLight = Color(0xFFFCFEFD);
  static const Color hairline = Color(0xFFDBE8E3);
  static const Color actionLine = Color(0xFFE6EFEB);
  static const Color tealMist = Color(0xFFDCEFEA);
  static const Color orange = Color(0xFFE8890C);
  static const Color danger = Color(0xFFC94D60);
  static const Color softRed = Color(0xFFE6A1AC);
  static const Color softRedLight = Color(0xFFF2CBD3);
  static const Color online = Color(0xFF3BAE7E);
  static const Color offline = Color(0xFFB9C5C2);
  static const Color frostBackground = Color(0xFFF3F7F6);
  static const Color blobMint = Color(0xFFCFE9E1);
  static const Color blobPeriwinkle = Color(0xFFD9E0F7);
  static const Color blobTeal = Color(0xFFD3EEE8);
  static const Color blobLavender = Color(0xFFE1E6FA);

  static const Color lightBackground = Color(0xFFEEF5F2);

  // Dark surfaces follow the same order as the window, page and raised glass.
  static const Color darkBackground = Color(0xFF101418);
  static const Color darkSurface = Color(0xFF191F25);
  static const Color darkCard = Color(0xFF262D34);
  static const Color darkDialog = Color(0xFF20272E);
  static const Color darkInput = Color(0xFF141A1F);
  static const Color darkBorder = Color(0xFF414D57);
  static const Color darkDivider = Color(0x1AEDF3F6);
  static const Color darkBarrier = Color(0x80070B0E);
  static const Color darkShadow = Color(0x42000000);
  static const Color darkWallpaperTint = Color(0x520C1E25);
  static const Color darkExpiredTint = Color(0x80101418);
  static const darkBlobs = [
    Color(0xFF205452), Color(0xFF23374C),
    Color(0xFF164241), Color(0xFF22303D),
  ];
  static const darkPageGlass = [Color(0xD81B2026), Color(0xC2181D23)];
  static const darkCardGlass = [Color(0xE02A3138), Color(0xBD252C33)];
  static const darkDialogGlass = [Color(0xF020272E), Color(0xE11D242B)];

  static const Color darkText = Color(0xFFEDF3F6);
  static const Color darkSecondary = Color(0xFFBFCBD4);
  static const Color darkMuted = Color(0xFF9DADB9);
  static const Color darkAccent = Color(0xFF60D7C6);
  static const Color darkOnAccent = Color(0xFF092521);
  static const Color darkSelected = Color(0xFF1B4446);
  static const Color darkHover = Color(0x1460D7C6);
  static const Color darkSuccess = Color(0xFF68DDA2);
  static const Color darkOffline = Color(0xFF87949F);
  static const Color darkWarning = Color(0xFFF1BF70);
  static const Color darkDanger = Color(0xFFFF9197);
  static const Color darkDangerFill = Color(0xFFA03345);
  static const Color darkBlue = Color(0xFF176394);
  static const Color darkTeal = Color(0xFF08736C);

  static const LinearGradient darkBrandGradient = LinearGradient(
    colors: [darkBlue, darkTeal],
    begin: Alignment.topLeft,
    end: Alignment.bottomRight,
  );

  static const LinearGradient brandGradient = LinearGradient(
    colors: [indigo, deepTeal],
    begin: Alignment.topLeft,
    end: Alignment.bottomRight,
  );

  static bool isDark(BuildContext context) =>
      Theme.of(context).brightness == Brightness.dark;

  static LinearGradient gradient(BuildContext context) =>
      macStyle(context) != null
          ? const LinearGradient(colors: [Color(0xFF717781), Color(0xFF717781)])
          : isDark(context) ? darkBrandGradient : brandGradient;

  static Color text(BuildContext context) =>
      macStyle(context)?.text ?? (isDark(context) ? darkText : ink);

  static Color subText(BuildContext context) =>
      macStyle(context)?.secondary ?? (isDark(context) ? darkMuted : muted);

  // Small type needs more contrast than icons on translucent surfaces.
  static Color caption(BuildContext context) =>
      macStyle(context)?.secondary ?? (isDark(context) ? darkSecondary : const Color(0xFF475F5B));

  static Color accentText(BuildContext context) =>
      macStyle(context)?.accent ?? (isDark(context) ? darkAccent : const Color(0xFF20675A));

  static Color positiveText(BuildContext context) =>
      macStyle(context)?.success ?? (isDark(context) ? darkSuccess : const Color(0xFF176343));

  static Color warningText(BuildContext context) =>
      macStyle(context)?.warning ?? (isDark(context) ? darkWarning : const Color(0xFF894B06));

  static Color dangerText(BuildContext context) =>
      macStyle(context)?.danger ?? (isDark(context) ? darkDanger : const Color(0xFFA32F45));

  static Color warning(BuildContext context) =>
      macStyle(context)?.warning ?? (isDark(context) ? darkWarning : orange);

  static Color destructive(BuildContext context) =>
      macStyle(context)?.danger ?? (isDark(context) ? darkDanger : danger);

  static Color statusDot(BuildContext context, bool? connected) =>
      macStyle(context) != null
          ? (connected == true ? const Color(0xFF30B85A) : const Color(0xFF99999E))
          : isDark(context)
          ? (connected == true ? darkSuccess : darkOffline)
          : (connected == true ? online : offline);

  static Color card(BuildContext context) =>
      macStyle(context)?.surface ?? (isDark(context) ? darkCard : Colors.white);

  static Color page(BuildContext context) =>
      macStyle(context)?.page ?? (isDark(context) ? darkBackground : lightBackground);

  static Color accent(BuildContext context) =>
      macStyle(context)?.accent ?? (isDark(context) ? darkAccent : teal);

  static Color panel(BuildContext context) =>
      macStyle(context)?.field ?? (isDark(context) ? darkInput : panelLight);

  static Color line(BuildContext context) =>
      macStyle(context)?.line ?? (isDark(context) ? darkBorder : hairline);

  static Color actionBorder(BuildContext context) =>
      macStyle(context)?.line ?? (isDark(context) ? darkBorder : actionLine);

  static Color detailSubtitle(BuildContext context) =>
      macStyle(context)?.secondary ?? (isDark(context) ? darkMuted : subtitle);

  static List<BoxShadow> sidebarShadow(BuildContext context) => [
        BoxShadow(
            color: isDark(context) ? darkShadow : ink.withOpacity(0.08), blurRadius: 2,
            offset: const Offset(0, 1)),
        BoxShadow(
            color: accent(context).withOpacity(isDark(context) ? 0.05 : 0.10),
            blurRadius: 12, offset: const Offset(0, 4)),
      ];

  static List<BoxShadow> cardShadow(BuildContext context) => [
        BoxShadow(
          color: isDark(context)
              ? darkShadow
              : ink.withOpacity(0.05),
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
  if (useZhidieMacStyle) {
    return ZhidieMacStyle(dark).theme(base);
  }
  final accent = dark ? ZhidieColors.darkAccent : ZhidieColors.teal;
  final button = accent;
  final foreground = dark ? ZhidieColors.darkText : ZhidieColors.ink;
  final muted = dark ? ZhidieColors.darkMuted : ZhidieColors.muted;
  final surface = dark ? ZhidieColors.darkCard : Colors.white;
  final line = dark ? ZhidieColors.darkBorder : ZhidieColors.hairline;
  final divider = dark ? ZhidieColors.darkDivider : line;
  final inputError = dark ? ZhidieColors.darkDanger : base.colorScheme.error;
  final text = _typography(foreground, muted);
  final shape = RoundedRectangleBorder(borderRadius: BorderRadius.circular(10));
  const buttonShape = StadiumBorder();
  const padding = EdgeInsets.symmetric(horizontal: 18, vertical: 8);
  const minimumSize = Size(64, 36);
  OutlineInputBorder border(Color color, [double width = 1]) =>
      OutlineInputBorder(
        borderRadius: BorderRadius.circular(10),
        borderSide: BorderSide(color: color, width: width),
      );
  return base.copyWith(
    extensions: [
      for (final value in base.extensions.values.where((v) => v is! TabbarTheme))
        if (dark && value is ColorThemeExtension)
          value.copyWith(
            border: line, border2: ZhidieColors.darkSecondary, border3: line,
            divider: divider, highlight: ZhidieColors.darkSelected,
            drag_indicator: muted, shadow: ZhidieColors.darkShadow,
            errorBannerBg: Color.alphaBlend(
                ZhidieColors.darkDanger.withOpacity(.12), surface),
            me: ZhidieColors.darkSuccess,
            toastBg: ZhidieColors.darkDialog.withOpacity(.96),
            toastText: foreground,
          )
        else
          value,
      _zhidieTabbarTheme(dark),
    ],
    primaryColor: button,
    focusColor: accent.withOpacity(0.12),
    hoverColor: dark ? ZhidieColors.darkHover : base.hoverColor,
    scaffoldBackgroundColor:
        dark ? ZhidieColors.darkBackground : ZhidieColors.lightBackground,
    canvasColor: surface,
    cardColor: surface,
    dialogBackgroundColor: dark ? ZhidieColors.darkDialog : Colors.white,
    hintColor: muted,
    dividerColor: divider,
    textTheme: text,
    primaryTextTheme: _typography(Colors.white, Colors.white70),
    colorScheme: base.colorScheme.copyWith(
      primary: accent,
      onPrimary: dark ? ZhidieColors.darkOnAccent : Colors.white,
      secondary: accent,
      onSecondary: dark ? ZhidieColors.darkOnAccent : base.colorScheme.onSecondary,
      error: dark ? ZhidieColors.darkDanger : ZhidieColors.danger,
      onError: dark ? ZhidieColors.darkBackground : base.colorScheme.onError,
      surface: surface,
      onSurface: foreground,
      onSurfaceVariant: dark ? ZhidieColors.darkSecondary : null,
      outline: line,
      // ignore: deprecated_member_use
      background: dark ? ZhidieColors.darkSurface : ZhidieColors.lightBackground,
    ),
    inputDecorationTheme: base.inputDecorationTheme.copyWith(
      filled: true,
      isDense: true,
      fillColor: dark ? ZhidieColors.darkInput : ZhidieColors.panelLight,
      contentPadding: const EdgeInsets.symmetric(horizontal: 14, vertical: 12),
      labelStyle: text.bodyMedium?.copyWith(color: muted),
      hintStyle: text.bodyMedium?.copyWith(color: muted),
      helperStyle: text.bodySmall,
      errorStyle: text.bodySmall?.copyWith(color: inputError),
      border: border(line),
      enabledBorder: border(line),
      disabledBorder: border(line.withOpacity(0.5)),
      focusedBorder: border(accent, 1.5),
      errorBorder: border(inputError),
      focusedErrorBorder: border(inputError, 1.5),
    ),
    textSelectionTheme: TextSelectionThemeData(
      cursorColor: accent,
      selectionColor: accent.withOpacity(0.3),
      selectionHandleColor: accent,
    ),
    progressIndicatorTheme:
        ProgressIndicatorThemeData(color: accent),
    elevatedButtonTheme: ElevatedButtonThemeData(
      style: ElevatedButton.styleFrom(
        backgroundColor: Colors.transparent,
        backgroundBuilder: zhidieGradientButtonLayer,
        foregroundColor: Colors.white,
        disabledForegroundColor: Colors.white.withOpacity(.75),
        disabledBackgroundColor: Colors.transparent,
        elevation: 0,
        textStyle: text.labelLarge,
        padding: padding,
        minimumSize: minimumSize,
        shape: buttonShape,
      ),
    ),
    filledButtonTheme: FilledButtonThemeData(
      style: FilledButton.styleFrom(
        backgroundColor: Colors.transparent,
        backgroundBuilder: zhidieGradientButtonLayer,
        foregroundColor: Colors.white,
        disabledForegroundColor: Colors.white.withOpacity(.75),
        disabledBackgroundColor: Colors.transparent,
        textStyle: text.labelLarge,
        padding: padding,
        minimumSize: minimumSize,
        shape: buttonShape,
      ),
    ),
    outlinedButtonTheme: OutlinedButtonThemeData(
      style: OutlinedButton.styleFrom(
        backgroundBuilder: zhidieFrostButtonLayer,
        foregroundColor: accent,
        disabledForegroundColor: muted,
        side: BorderSide.none,
        textStyle: text.labelLarge,
        padding: padding,
        minimumSize: minimumSize,
        shape: buttonShape,
      ),
    ),
    textButtonTheme: TextButtonThemeData(
      style: TextButton.styleFrom(
        backgroundBuilder: _hoverGlassButtonLayer,
        foregroundColor: accent,
        disabledForegroundColor: muted,
        textStyle: text.labelLarge,
        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
        minimumSize: minimumSize,
        shape: buttonShape,
      ),
    ),
    dialogTheme: base.dialogTheme.copyWith(
      barrierColor: zhidieDesktopClient
          ? (dark ? ZhidieColors.darkBarrier : const Color(0x2E13243F))
          : base.dialogTheme.barrierColor,
      backgroundColor: dark ? ZhidieColors.darkDialog : Colors.white,
      surfaceTintColor: Colors.transparent,
      elevation: 8,
      shadowColor: dark ? ZhidieColors.darkShadow : ZhidieColors.ink.withOpacity(0.12),
      iconColor: accent,
      actionsPadding: const EdgeInsets.fromLTRB(24, 0, 24, 24),
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(16),
        side: BorderSide(color: line),
      ),
      titleTextStyle: text.titleLarge?.copyWith(fontSize: 17),
      contentTextStyle: text.bodyMedium?.copyWith(
          color: dark ? ZhidieColors.darkSecondary : muted),
    ),
    checkboxTheme: base.checkboxTheme.copyWith(
      fillColor: MaterialStateProperty.resolveWith<Color?>((states) {
        if (states.contains(MaterialState.disabled)) return muted.withOpacity(0.35);
        return states.contains(MaterialState.selected) ? accent : null;
      }),
      checkColor: MaterialStatePropertyAll(
          dark ? ZhidieColors.darkOnAccent : Colors.white),
    ),
    radioTheme: base.radioTheme.copyWith(
      fillColor: MaterialStateProperty.resolveWith<Color?>((states) {
        if (states.contains(MaterialState.disabled)) return muted.withOpacity(0.35);
        return states.contains(MaterialState.selected) ? accent : muted;
      }),
    ),
    switchTheme: base.switchTheme.copyWith(
      thumbColor: MaterialStateProperty.resolveWith<Color?>((states) {
        if (states.contains(MaterialState.disabled)) return muted;
        return states.contains(MaterialState.selected)
            ? (dark ? ZhidieColors.darkOnAccent : Colors.white) : surface;
      }),
      trackColor: MaterialStateProperty.resolveWith<Color?>((states) {
        if (states.contains(MaterialState.disabled)) return line;
        return states.contains(MaterialState.selected)
            ? accent
            : muted.withOpacity(0.25);
      }),
    ),
    tooltipTheme: TooltipThemeData(
      waitDuration: const Duration(milliseconds: 500),
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
      textStyle: text.bodySmall?.copyWith(color: Colors.white),
      decoration: BoxDecoration(
        color: dark ? ZhidieColors.darkDialog : ZhidieColors.nightBlue,
        borderRadius: BorderRadius.circular(8),
        border: Border.all(color: Colors.white12),
      ),
    ),
    dividerTheme: DividerThemeData(color: divider, thickness: 1),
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
  final accent = dark ? ZhidieColors.darkAccent : MyTheme.accent;
  final muted = dark ? ZhidieColors.darkMuted : ZhidieColors.muted;
  return TabbarTheme(
    selectedTabIconColor: accent,
    unSelectedTabIconColor: muted,
    selectedTextColor: dark ? ZhidieColors.darkText : ZhidieColors.ink,
    unSelectedTextColor: muted,
    selectedIconColor: accent,
    unSelectedIconColor: muted,
    dividerColor: dark ? ZhidieColors.darkDivider : ZhidieColors.ink.withOpacity(0.08),
    hoverColor: accent.withOpacity(0.06),
    closeHoverColor: accent.withOpacity(0.12),
    selectedTabBackgroundColor: dark ? ZhidieColors.darkSelected : Colors.white,
  );
}

bool zhidieUnifiedHeader(DesktopTabType tabType) =>
    zhidieDesktopClient && tabType == DesktopTabType.main;

Widget zhidieTitleBar(
        BuildContext context, DesktopTabType tabType, Widget child) =>
    zhidieDesktopClient &&
            !(tabType == DesktopTabType.cm && zhidieMacClient) &&
            tabType != DesktopTabType.install
        ? Material(
            color: tabType == DesktopTabType.main || tabType == DesktopTabType.cm ||
                tabType == DesktopTabType.fileTransfer
                ? Colors.transparent : ZhidieColors.page(context),
            child: tabType == DesktopTabType.main
                ? macStyle(context)?.titleBar(child) ?? child : child)
        : child;

Widget zhidieTitleBrand(DesktopTabType tabType, Widget child) =>
    zhidieDesktopClient && tabType == DesktopTabType.fileTransfer
        ? const Icon(Icons.folder_open_rounded, size: 18, color: ZhidieColors.teal)
        : zhidieDesktopClient && (tabType == DesktopTabType.remoteScreen ||
            (tabType == DesktopTabType.cm && !zhidieMacClient))
        ? const ZhidieLogo(size: 18)
        : zhidieDesktopClient && tabType == DesktopTabType.main
        ? const ZhidieBrandTitle(logoSize: 18, fontSize: 13)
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

enum _ButtonGlass { primary, frost, danger }

/// Glass capsule behind theme buttons: tinted fill, white rim, a sheen over
/// the top half and a soft shadow; disabled buttons keep the glass, faded.
Widget _glassButtonLayer(BuildContext context, Set<MaterialState> states,
    Widget? child, _ButtonGlass kind, {bool shadow = true}) {
  final dark = ZhidieColors.isDark(context);
  final disabled = states.contains(MaterialState.disabled);
  final hot = states.contains(MaterialState.hovered) ||
      states.contains(MaterialState.pressed);
  final List<Color> fill;
  final Color glow;
  switch (kind) {
    case _ButtonGlass.primary:
      fill = dark
          ? [for (final color in ZhidieColors.darkBrandGradient.colors)
              Color.lerp(color, Colors.white, hot ? .04 : 0)!]
          : [
              Color.lerp(ZhidieColors.indigo, Colors.white, hot ? .08 : 0)!.withOpacity(.88),
              Color.lerp(ZhidieColors.deepTeal, Colors.white, hot ? .06 : 0)!.withOpacity(.88),
            ];
      glow = dark ? ZhidieColors.darkTeal.withOpacity(.16)
          : ZhidieColors.deepTeal.withOpacity(.28);
      break;
    case _ButtonGlass.frost:
      fill = dark
          ? [ZhidieColors.darkBorder.withOpacity(hot ? .78 : .48),
              ZhidieColors.darkBorder.withOpacity(hot ? .52 : .24)]
          : [Colors.white.withOpacity(hot ? .92 : .82),
              Colors.white.withOpacity(hot ? .66 : .52),
              Colors.white.withOpacity(hot ? .82 : .70)];
      glow = dark ? Colors.black.withOpacity(.16) : ZhidieColors.ink.withOpacity(.10);
      break;
    case _ButtonGlass.danger:
      fill = dark
          ? [ZhidieColors.darkDanger.withOpacity(hot ? .16 : .10),
              ZhidieColors.darkDanger.withOpacity(hot ? .12 : .06)]
          : [Colors.white.withOpacity(hot ? .92 : .82),
              ZhidieColors.softRedLight.withOpacity(hot ? .6 : .45)];
      glow = ZhidieColors.destructive(context).withOpacity(dark ? .06 : .12);
      break;
  }
  final primary = kind == _ButtonGlass.primary;
  final rim = dark && kind == _ButtonGlass.danger
      ? ZhidieColors.darkDanger.withOpacity(.30)
      : Colors.white.withOpacity(dark ? (primary ? .20 : .12) : (primary ? .55 : .95));
  final layer = DecoratedBox(
    decoration: BoxDecoration(
      borderRadius: BorderRadius.circular(999),
      gradient: LinearGradient(begin: Alignment.topLeft,
          end: Alignment.bottomRight, colors: fill),
      border: Border.all(color: rim, width: 1.2),
      boxShadow: disabled || !shadow ? null
          : [BoxShadow(color: glow, offset: const Offset(0, 5), blurRadius: 15)],
    ),
    child: DecoratedBox(
      decoration: BoxDecoration(
        borderRadius: BorderRadius.circular(999),
        gradient: LinearGradient(
          begin: Alignment.topCenter, end: Alignment.bottomCenter,
          stops: const [0, .5],
          colors: [Colors.white.withOpacity(dark
              ? (primary ? .07 : .05) : (primary ? .32 : .50)), Colors.white.withOpacity(0)]),
      ),
      child: child,
    ),
  );
  return disabled ? Opacity(opacity: .5, child: layer) : layer;
}

/// Filled / elevated buttons: brand-tinted glass.
Widget zhidieGradientButtonLayer(
        BuildContext context, Set<MaterialState> states, Widget? child) =>
    _glassButtonLayer(context, states, child, _ButtonGlass.primary);

/// Outlined buttons: frosted white glass.
Widget zhidieFrostButtonLayer(
        BuildContext context, Set<MaterialState> states, Widget? child) =>
    _glassButtonLayer(context, states, child, _ButtonGlass.frost);

/// Destructive actions (uninstall, delete): frosted glass with a red tint.
Widget zhidieDangerButtonLayer(
        BuildContext context, Set<MaterialState> states, Widget? child) =>
    macStyle(context) != null ? zhidiePlainButtonLayer(context, states, child)
        : _glassButtonLayer(context, states, child, _ButtonGlass.danger);

/// For text buttons drawn on dark glass, where the hover frost would hide
/// their light text.
Widget zhidiePlainButtonLayer(
        BuildContext context, Set<MaterialState> states, Widget? child) =>
    child ?? const SizedBox();

Widget _hoverGlassButtonLayer(
    BuildContext context, Set<MaterialState> states, Widget? child) {
  final hot = !states.contains(MaterialState.disabled) &&
      (states.contains(MaterialState.hovered) ||
          states.contains(MaterialState.pressed));
  return hot
      ? _glassButtonLayer(context, states, child, _ButtonGlass.frost, shadow: false)
      : child ?? const SizedBox();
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
        color: (ZhidieColors.isDark(context)
            ? ZhidieColors.darkBackground : ZhidieColors.nightBlue).withOpacity(0.88),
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

import 'package:flutter/material.dart';

import '../common.dart' show ColorThemeExtension, desktopType, DesktopType;
import '../desktop/widgets/tabbar_widget.dart' show TabbarTheme;
import 'zhidie_expiry.dart';
import 'zhidie_platform.dart';

bool get useZhidieMacStyle => zhidieMacClient && desktopType != DesktopType.cm;

/// Installed only in the Mac client. Descendants (including dialogs and
/// subwindows) can pick up the appearance without querying the native bridge.
class ZhidieMacStyle extends ThemeExtension<ZhidieMacStyle> {
  const ZhidieMacStyle(this.dark);

  final bool dark;
  static const sidebarWidth = 224.0;
  static const inputIcon = BoxConstraints.tightFor(width: 34, height: 32);
  static const pageInsets = EdgeInsets.fromLTRB(28, 10, 28, 28);
  static const controlRadius = BorderRadius.all(Radius.circular(7));

  @override
  ZhidieMacStyle copyWith({bool? dark}) => ZhidieMacStyle(dark ?? this.dark);

  @override
  ZhidieMacStyle lerp(ZhidieMacStyle? other, double t) => t < .5 ? this : other ?? this;

  Color get page => dark ? const Color(0xFF1E1E20) : const Color(0xFFF7F7F8);
  Color get sidebar => dark ? const Color(0xFF29292C) : const Color(0xFFECECEF);
  Color get surface => dark ? const Color(0xFF2B2B2E) : Colors.white;
  Color get field => dark ? const Color(0xFF38383B) : Colors.white;
  Color get line => dark ? const Color(0xFF434346) : const Color(0xFFDDDEE1);
  Color get text => dark ? const Color(0xFFF5F5F6) : const Color(0xFF1D1D1F);
  Color get secondary => dark ? const Color(0xFFB9B9BF) : const Color(0xFF646469);
  Color get accent => dark ? const Color(0xFF67D5BF) : const Color(0xFF196F60);
  Color get primary => dark ? const Color(0xFF238473) : const Color(0xFF227D6C);
  Color get selection => dark ? const Color(0xFF29564F) : const Color(0xFFCDE6E1);
  Color get hover => dark ? Colors.white10 : const Color(0x0C000000);
  Color get warning => dark ? const Color(0xFFFFB44D) : const Color(0xFFAC5500);
  Color get danger => dark ? const Color(0xFFFF857E) : const Color(0xFFC8332C);
  Color get success => dark ? const Color(0xFF51D678) : const Color(0xFF228143);

  BoxDecoration get group => BoxDecoration(
        color: surface,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: line, width: .75),
      );

  Widget sidePanel(Widget child) => SizedBox(
        width: sidebarWidth,
        child: DecoratedBox(
          decoration: BoxDecoration(
            color: sidebar,
            border: Border(right: BorderSide(color: dark ? Colors.black38 : Colors.black12)),
          ),
          child: child,
        ),
      );

  Widget titleBar(Widget child) => Stack(fit: StackFit.expand, children: [
        ColoredBox(color: page),
        Align(alignment: Alignment.centerLeft, child: sidePanel(const SizedBox.expand())),
        child,
      ]);

  Widget section(Widget child, {required double width}) => Align(
        alignment: Alignment.topCenter,
        child: ConstrainedBox(constraints: BoxConstraints(maxWidth: width), child: child),
      );

  Widget sidebarIcon(Widget icon, bool selected) =>
      icon is Icon ? Icon(icon.icon, size: 18, color: selected ? accent : secondary) : icon;

  Widget deviceSubtitle(bool? online, ZhidieExpiry expiry) {
    final status = online == null
        ? '检测中'
        : online
            ? '在线'
            : '离线';
    final date = expiry.dateText;
    return Text.rich(
        TextSpan(children: [
          TextSpan(text: status),
          if (expiry.isExpiringSoon)
            TextSpan(text: ' · 即将到期', style: TextStyle(color: warning))
          else if (date != null)
            TextSpan(text: ' · $date 到期'),
        ]),
        maxLines: 1,
        overflow: TextOverflow.ellipsis,
        style: TextStyle(fontSize: 11, color: secondary));
  }

  Widget device(BuildContext context,
      {required bool expired, required VoidCallback connect, required Widget actions}) {
    final bezel = dark ? const Color(0xFF67686A) : const Color(0xFF343537);
    final stand = dark ? const Color(0xFF858589) : const Color(0xFFADAFB4);
    return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      Padding(
        padding: const EdgeInsets.only(top: 24, bottom: 30),
        child: Column(children: [
          MouseRegion(
              cursor: expired ? MouseCursor.defer : SystemMouseCursors.click,
              child: GestureDetector(
                  excludeFromSemantics: true,
                  onTap: expired ? null : connect,
                  child: Container(
                    width: 194,
                    height: 118,
                    clipBehavior: Clip.antiAlias,
                    decoration: BoxDecoration(
                      color: bezel,
                      borderRadius: BorderRadius.circular(9),
                      border: Border.all(color: bezel, width: 5),
                    ),
                    child: ClipRRect(
                        borderRadius: BorderRadius.circular(5),
                        child: expired
                            ? ColoredBox(
                                color: sidebar,
                                child: Icon(Icons.event_busy_outlined, color: secondary, size: 34))
                            : Image.asset('assets/zhidie_hero.png', fit: BoxFit.cover)),
                  ))),
          Container(width: 36, height: 14, color: stand),
          Container(
              width: 68,
              height: 4,
              decoration: BoxDecoration(color: stand, borderRadius: BorderRadius.circular(2))),
          const SizedBox(height: 22),
          if (expired)
            Text('已到期，请联系客服', style: TextStyle(color: danger))
          else
            TextButton(
                onPressed: connect,
                style: Theme.of(context)
                    .elevatedButtonTheme
                    .style
                    ?.copyWith(minimumSize: const WidgetStatePropertyAll(Size(126, 30))),
                child: const Text('进入桌面 →')),
        ]),
      ),
      section(DecoratedBox(decoration: group, child: SizedBox(height: 44, child: actions)),
          width: 680),
    ]);
  }

  double toolbarInset(BuildContext context) =>
      ((MediaQuery.sizeOf(context).width - 680) / 2).clamp(8.0, double.infinity).toDouble();

  Widget floatingPanel(Widget child, {required bool toolbar}) => Container(
        clipBehavior: Clip.antiAlias,
        decoration: BoxDecoration(
          color: surface.withOpacity(.98),
          border: Border.all(color: line, width: .75, strokeAlign: BorderSide.strokeAlignOutside),
          borderRadius: BorderRadius.circular(toolbar ? 22 : 14),
          boxShadow: const [BoxShadow(color: Colors.black26, offset: Offset(0, 3), blurRadius: 12)],
        ),
        child: DefaultTextStyle.merge(style: TextStyle(color: text), child: child),
      );

  Widget toolButton(
      {required String? tooltip,
      required IconData icon,
      required VoidCallback? onPressed,
      bool? selected,
      double size = 36}) {
    final round = selected != null;
    return Container(
      width: size,
      height: round ? size : 30,
      decoration: BoxDecoration(
        shape: round ? BoxShape.circle : BoxShape.rectangle,
        borderRadius: round ? null : controlRadius,
        color: round ? (selected ? selection : hover) : surface,
        border: round ? null : Border.all(color: line),
      ),
      child: IconButton(
        tooltip: tooltip,
        onPressed: onPressed,
        color: selected == true ? accent : text,
        icon: Icon(icon, size: size >= 36 ? 19 : 17),
        padding: EdgeInsets.zero,
      ),
    );
  }

  Widget segments(List<String> options, int selected, ValueChanged<int> change) => Container(
        padding: const EdgeInsets.all(2),
        decoration: BoxDecoration(color: hover, borderRadius: controlRadius),
        child: Row(children: [
          for (final (i, label) in options.indexed)
            Expanded(
                child: TextButton(
              onPressed: () => change(i),
              style: TextButton.styleFrom(
                backgroundColor: selected == i ? (dark ? selection : field) : Colors.transparent,
                foregroundColor: selected == i ? text : secondary,
                padding: const EdgeInsets.symmetric(horizontal: 2),
                textStyle: const TextStyle(fontSize: 12),
              ),
              child: Text(label, maxLines: 1),
            )),
        ]),
      );

  ThemeData theme(ThemeData base) {
    TextStyle type(double size, [FontWeight weight = FontWeight.w400]) => TextStyle(
          fontFamily: '.AppleSystemUIFont',
          fontFamilyFallback: const ['PingFang SC', 'sans-serif'],
          fontSize: size,
          fontWeight: weight,
          height: 1.35,
          letterSpacing: 0,
          color: text,
        );
    final typography = TextTheme(
      headlineSmall: type(21, FontWeight.w600),
      titleLarge: type(20, FontWeight.w600),
      titleMedium: type(15, FontWeight.w600),
      titleSmall: type(13, FontWeight.w600),
      bodyLarge: type(13),
      bodyMedium: type(13),
      bodySmall: type(12).copyWith(color: secondary),
      labelLarge: type(13, FontWeight.w500),
      labelMedium: type(12, FontWeight.w500),
      labelSmall: type(11),
    );
    const shape = RoundedRectangleBorder(borderRadius: controlRadius);
    final button = ElevatedButton.styleFrom(
      visualDensity: VisualDensity.standard,
      minimumSize: const Size(60, 28),
      padding: const EdgeInsets.symmetric(horizontal: 13, vertical: 5),
      shape: shape,
      elevation: 0,
      shadowColor: Colors.transparent,
      surfaceTintColor: Colors.transparent,
      textStyle: typography.labelLarge,
      backgroundColor: primary,
      foregroundColor: Colors.white,
      disabledBackgroundColor: hover,
      disabledForegroundColor: secondary,
      tapTargetSize: MaterialTapTargetSize.shrinkWrap,
    );
    OutlineInputBorder outline(Color color, [double width = 1]) => OutlineInputBorder(
          borderRadius: controlRadius,
          borderSide: BorderSide(color: color, width: width),
        );
    final border = dark ? const Color(0xFF555558) : const Color(0xFFCECED1);
    return base.copyWith(
      extensions: [
        this,
        for (final e in base.extensions.values.where((e) => e is! TabbarTheme))
          if (e is ColorThemeExtension)
            e.copyWith(
                border: line,
                border2: border,
                border3: line,
                divider: line,
                highlight: selection,
                drag_indicator: secondary,
                toastBg: surface,
                toastText: text)
          else
            e,
        TabbarTheme(
          selectedTabIconColor: accent,
          unSelectedTabIconColor: secondary,
          selectedTextColor: text,
          unSelectedTextColor: secondary,
          selectedIconColor: accent,
          unSelectedIconColor: secondary,
          dividerColor: line,
          hoverColor: hover,
          closeHoverColor: hover,
          selectedTabBackgroundColor: selection,
        ),
      ],
      colorScheme: base.colorScheme.copyWith(
        primary: accent, onPrimary: dark ? page : Colors.white,
        secondary: accent, surface: surface, onSurface: text,
        onSurfaceVariant: secondary, outline: border, error: danger,
        // ignore: deprecated_member_use
        background: page,
      ),
      primaryColor: accent,
      scaffoldBackgroundColor: page,
      canvasColor: surface,
      cardColor: surface,
      dialogBackgroundColor: surface,
      dividerColor: line,
      focusColor: selection,
      hoverColor: hover,
      hintColor: secondary,
      splashFactory: NoSplash.splashFactory,
      textTheme: base.textTheme.merge(typography),
      primaryTextTheme: base.primaryTextTheme.merge(typography),
      iconTheme: IconThemeData(size: 18, color: secondary),
      inputDecorationTheme: InputDecorationTheme(
        filled: true,
        isDense: true,
        fillColor: field,
        contentPadding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
        hintStyle: type(13).copyWith(color: secondary),
        border: outline(border),
        enabledBorder: outline(border),
        focusedBorder: outline(accent, 1.5),
        errorBorder: outline(danger),
      ),
      textSelectionTheme:
          TextSelectionThemeData(cursorColor: accent, selectionColor: accent.withOpacity(.24)),
      elevatedButtonTheme: ElevatedButtonThemeData(style: button),
      filledButtonTheme: FilledButtonThemeData(style: button),
      outlinedButtonTheme: OutlinedButtonThemeData(
          style: button.copyWith(
        backgroundColor: WidgetStatePropertyAll(field),
        foregroundColor: WidgetStateProperty.resolveWith(
            (s) => s.contains(WidgetState.disabled) ? secondary : text),
        side: WidgetStatePropertyAll(BorderSide(color: border, width: .8)),
      )),
      textButtonTheme: TextButtonThemeData(
          style: TextButton.styleFrom(
        visualDensity: VisualDensity.standard,
        minimumSize: const Size(48, 28),
        shape: shape,
        foregroundColor: text,
        padding: const EdgeInsets.symmetric(horizontal: 9, vertical: 4),
        textStyle: typography.labelLarge,
        tapTargetSize: MaterialTapTargetSize.shrinkWrap,
      )),
      dividerTheme: DividerThemeData(color: line, thickness: .75),
      progressIndicatorTheme: ProgressIndicatorThemeData(color: accent),
      // copyWith keeps the type Flutter expects: DialogTheme on 3.24 (Windows), DialogThemeData on 3.44 (Mac).
      dialogTheme: base.dialogTheme.copyWith(
        barrierColor: Colors.black26,
        backgroundColor: surface,
        surfaceTintColor: Colors.transparent,
        elevation: 2,
        shadowColor: Colors.black26,
        shape: RoundedRectangleBorder(
            borderRadius: BorderRadius.circular(13), side: BorderSide(color: line)),
        titleTextStyle: type(16, FontWeight.w600),
        contentTextStyle: type(13),
        actionsPadding: const EdgeInsets.fromLTRB(18, 0, 18, 18),
      ),
      popupMenuTheme: PopupMenuThemeData(
        color: surface,
        textStyle: type(13),
        elevation: 5,
        shape: shape.copyWith(side: BorderSide(color: line)),
      ),
    );
  }
}

ZhidieMacStyle? macStyle(BuildContext context) => Theme.of(context).extension<ZhidieMacStyle>();

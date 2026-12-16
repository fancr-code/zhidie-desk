import 'dart:ui' show ImageFilter;

import 'package:flutter/material.dart';

import '../common.dart' hide Dialog;
import 'zhidie_platform.dart';
import 'zhidie_theme.dart';
import 'zhidie_glass.dart';

export 'zhidie_go.dart' show zhidieHandleGoLink;
export 'zhidie_tray.dart' show zhidieHandleTrayLink, zhidieKeepRunningInTray;

Color zhidieDialogBarrierColor(Color fallback, [BuildContext? context]) {
  if (!zhidieDesktopClient) return fallback;
  if (useZhidieMacStyle) return Colors.black26;
  // The shared overlay passes black45 for dark and black12 for light.
  final dark = context == null ? fallback == Colors.black45 : ZhidieColors.isDark(context);
  return dark ? ZhidieColors.darkBarrier : const Color(0x2E13243F);
}

Widget zhidieDialogBlur(Widget child) => !zhidieDesktopClient || useZhidieMacStyle ? child : ClipRect(
  child: BackdropFilter(filter: ImageFilter.blur(sigmaX: 6, sigmaY: 6),
    child: zhidieDialogSurface(child)));

Widget zhidieNativeDialog(BuildContext context, Widget child) =>
    ModalRoute.of(context) is DialogRoute<dynamic> ? zhidieDialogBlur(child)
        : zhidieDialogSurface(child);

Widget zhidieDialogSurface(Widget child) => !zhidieDesktopClient || useZhidieMacStyle || child is! AlertDialog ||
    child is _FrostAlertDialog ? child : _FrostAlertDialog(child);

class _FrostAlertDialog extends AlertDialog {
  _FrostAlertDialog(AlertDialog dialog) : super(
    key: dialog.key, icon: dialog.icon, iconPadding: dialog.iconPadding,
    iconColor: dialog.iconColor, title: dialog.title, titlePadding: dialog.titlePadding,
    titleTextStyle: dialog.titleTextStyle, content: dialog.content,
    contentPadding: dialog.contentPadding, contentTextStyle: dialog.contentTextStyle,
    actions: dialog.actions, actionsPadding: dialog.actionsPadding,
    actionsAlignment: dialog.actionsAlignment,
    actionsOverflowAlignment: dialog.actionsOverflowAlignment,
    actionsOverflowDirection: dialog.actionsOverflowDirection,
    actionsOverflowButtonSpacing: dialog.actionsOverflowButtonSpacing,
    buttonPadding: dialog.buttonPadding, backgroundColor: dialog.backgroundColor,
    elevation: dialog.elevation, shadowColor: dialog.shadowColor,
    surfaceTintColor: dialog.surfaceTintColor, semanticLabel: dialog.semanticLabel,
    insetPadding: dialog.insetPadding, clipBehavior: dialog.clipBehavior,
    shape: dialog.shape, alignment: dialog.alignment, scrollable: dialog.scrollable);

  @override
  Widget build(BuildContext context) {
    // Keep AlertDialog's intrinsic layout, scrolling, actions and semantics.
    final built = super.build(context);
    if (built is! Dialog || built.child == null) return built;
    return Dialog(key: built.key, backgroundColor: Colors.transparent, elevation: 0,
      shadowColor: Colors.transparent, surfaceTintColor: Colors.transparent,
      insetPadding: built.insetPadding, alignment: built.alignment,
      insetAnimationDuration: built.insetAnimationDuration,
      insetAnimationCurve: built.insetAnimationCurve,
      shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(20)),
      child: ZhidieFrost(radius: 20, darkGradient: ZhidieColors.darkDialogGlass,
          child: built.child!));
  }
}

class ZhidieDialogIcon extends StatelessWidget {
  final IconData icon;
  final Color? color;
  final String? semanticLabel;
  const ZhidieDialogIcon({Key? key, required this.icon, this.color, this.semanticLabel})
      : super(key: key);

  @override
  Widget build(BuildContext context) {
    final tint = color == ZhidieColors.orange ? ZhidieColors.warning(context)
        : color == ZhidieColors.danger ? ZhidieColors.destructive(context)
        : color ?? (icon == Icons.check_circle_outline && ZhidieColors.isDark(context)
            ? ZhidieColors.darkSuccess : ZhidieColors.accent(context));
    return Container(
      width: 40,
      height: 40,
      alignment: Alignment.center,
      decoration: BoxDecoration(color: tint.withOpacity(0.10), shape: BoxShape.circle),
      child: Icon(icon, size: 22, color: tint, semanticLabel: semanticLabel),
    );
  }
}

Widget zhidieMsgboxIcon(String type) {
  final error = type.contains('error') || type == 're-input-password';
  final warning = type.contains('warn') || type.contains('uac') ||
      type.contains('wait') || type.contains('insecure');
  final icon = error ? Icons.error_outline
      : warning ? Icons.warning_amber_rounded
      : type.contains('success') ? Icons.check_circle_outline
      : type.contains('password') ? Icons.lock_outline : Icons.info_outline;
  return Padding(
    padding: const EdgeInsets.only(right: 16),
    child: ZhidieDialogIcon(icon: icon, color: error ? ZhidieColors.danger
        : warning ? ZhidieColors.orange : null),
  );
}

Widget? zhidieDialogHeading(BuildContext context, Widget? title) {
  if (!zhidieDesktopClient || title == null) return title;
  final style = Theme.of(context).dialogTheme.titleTextStyle;
  Widget restyle(Widget child) {
    if (child is Text) {
      return Text.rich(child.textSpan ?? TextSpan(text: child.data),
        key: child.key,
        style: child.style?.merge(style) ?? style,
        textAlign: child.textAlign,
        textDirection: child.textDirection,
        locale: child.locale,
        softWrap: child.softWrap,
        overflow: child.overflow,
        maxLines: child.maxLines,
        semanticsLabel: child.semanticsLabel,
      );
    }
    if (child is Icon && child.icon != null) {
      final error = [Icons.error, Icons.error_outline, Icons.cancel,
          Icons.cancel_outlined].contains(child.icon);
      final warning = [Icons.warning, Icons.warning_amber_rounded,
          Icons.warning_outlined].contains(child.icon);
      return ZhidieDialogIcon(icon: child.icon!, semanticLabel: child.semanticLabel,
          color: error ? ZhidieColors.danger
          : warning ? ZhidieColors.orange : null);
    }
    if (child is Expanded) {
      return Expanded(key: child.key, flex: child.flex, child: restyle(child.child));
    }
    if (child is Padding) {
      return Padding(key: child.key, padding: child.padding, child:
          child.child == null ? null : restyle(child.child!));
    }
    return child;
  }
  if (title is Row) {
    return Row(key: title.key, mainAxisSize: title.mainAxisSize,
      mainAxisAlignment: title.mainAxisAlignment,
      crossAxisAlignment: title.crossAxisAlignment,
      textDirection: title.textDirection, verticalDirection: title.verticalDirection,
      textBaseline: title.textBaseline,
      children: title.children.map((child) {
        final styled = restyle(child);
        return child is Text || (child is Padding && child.child is Text)
            ? Flexible(child: styled) : styled;
      }).toList());
  }
  if (title is Text) {
    return Row(mainAxisSize: MainAxisSize.min, children: [
      const ZhidieDialogIcon(icon: Icons.info_outline),
      const SizedBox(width: 12),
      Flexible(child: restyle(title)),
    ]);
  }
  return title;
}

EdgeInsetsGeometry zhidieDialogPadding(EdgeInsetsGeometry fallback,
        {bool actions = false}) => !zhidieDesktopClient ? fallback
    : actions ? const EdgeInsets.fromLTRB(24, 0, 24, 24) : const EdgeInsets.all(24);

List<Widget>? zhidieDialogActions(BuildContext context, List<Widget>? actions) {
  if (!zhidieDesktopClient || actions == null) return actions;
  final style = Theme.of(context).textButtonTheme.style?.copyWith(
    side: MaterialStatePropertyAll(BorderSide(color: ZhidieColors.line(context))),
  );
  return actions.map((child) => TextButtonTheme(
      data: TextButtonThemeData(style: style), child: child)).toList();
}

Color zhidieDialogLinkColor() => !zhidieDesktopClient ? Colors.blue
    : MyTheme.currentThemeMode() == ThemeMode.dark
        ? ZhidieColors.darkAccent : ZhidieColors.teal;

import 'package:flutter/material.dart';

import 'zhidie_platform.dart';
import 'zhidie_theme.dart';
import 'zhidie_glass.dart';

class ZhidieShell extends StatelessWidget {
  final Widget sidebar;
  final Widget child;

  const ZhidieShell({Key? key, required this.sidebar, required this.child})
      : super(key: key);

  @override
  Widget build(BuildContext context) {
    final mac = macStyle(context);
    if (mac != null) {
      return ColoredBox(color: mac.page, child: Row(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          mac.sidePanel(Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            const Padding(padding: EdgeInsets.fromLTRB(20, 10, 12, 14),
                child: ZhidieBrandTitle(logoSize: 23, fontSize: 14)),
            Expanded(child: sidebar),
          ])),
          Expanded(child: Center(child: ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 980), child: SizedBox.expand(child: child)))),
        ],
      ));
    }
    return ZhidieBackdrop(
        child: Row(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            SizedBox(width: zhidieDesktopClient && MediaQuery.sizeOf(context).width >= 1040 ? 220 : 200,
                child: sidebar),
            Expanded(
              child: ZhidieFrost(radius: 18,
                darkGradient: ZhidieColors.darkPageGlass,
                borderRadius: const BorderRadius.only(topLeft: Radius.circular(18)),
                child: child),
            ),
          ],
        ),
      );
  }
}

class ZhidieSidebarRow extends StatefulWidget {
  final Widget leading;
  final String label;
  final Widget? trailing;
  final Widget? subtitle;
  final bool selected;
  final bool expired;
  final VoidCallback onTap;

  const ZhidieSidebarRow({
    Key? key,
    required this.leading,
    required this.label,
    required this.onTap,
    this.trailing,
    this.subtitle,
    this.selected = false,
    this.expired = false,
  }) : super(key: key);

  @override
  State<ZhidieSidebarRow> createState() => _ZhidieSidebarRowState();
}

class _ZhidieSidebarRowState extends State<ZhidieSidebarRow> {
  bool _hover = false;

  @override
  Widget build(BuildContext context) => MouseRegion(
        onEnter: (_) => setState(() => _hover = true),
        onExit: (_) => setState(() => _hover = false),
        child: Padding(
          padding: EdgeInsets.symmetric(vertical: macStyle(context) == null ? 3 : 1),
          child: zhidieSidebarSurface(context, widget.selected, _hover, Material(
            type: MaterialType.transparency,
            child: InkWell(
              borderRadius: BorderRadius.circular(9),
              onTap: widget.onTap,
              child: Padding(
                padding: EdgeInsets.symmetric(horizontal: 10,
                    vertical: widget.subtitle == null ? 8 : 5),
                child: Row(children: [
                  Opacity(opacity: widget.expired ? 0.45 : 1,
                      child: macStyle(context)?.sidebarIcon(widget.leading, widget.selected)
                          ?? widget.leading),
                  const SizedBox(width: 9),
                  Expanded(
                    child: widget.subtitle != null
                        ? Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                            Text(widget.label, maxLines: 1, overflow: TextOverflow.ellipsis,
                                style: TextStyle(fontSize: 13, fontWeight:
                                    widget.selected ? FontWeight.w600 : FontWeight.w400)),
                            widget.subtitle!,
                          ])
                        : Text(widget.label,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                          fontSize: 13,
                          fontWeight: widget.selected
                              ? FontWeight.w600 : FontWeight.w400,
                          color: widget.expired
                              ? ZhidieColors.subText(context)
                              : macStyle(context)?.text ?? (ZhidieColors.isDark(context) && !widget.selected
                                  ? ZhidieColors.darkSecondary : ZhidieColors.text(context)),
                        )),
                  ),
                  if (widget.trailing != null) ...[
                    const SizedBox(width: 6),
                    widget.trailing!,
                  ],
                ]),
              ),
            ),
          )),
        ),
      );
}

class ZhidieHeroCard extends StatefulWidget {
  final bool expired;
  final VoidCallback onConnect;
  final Widget actions;

  const ZhidieHeroCard({Key? key, required this.expired,
    required this.onConnect, required this.actions}) : super(key: key);

  @override
  State<ZhidieHeroCard> createState() => _ZhidieHeroCardState();
}

class _ZhidieHeroCardState extends State<ZhidieHeroCard> {
  bool _hover = false;

  @override
  Widget build(BuildContext context) {
    final mac = macStyle(context);
    if (mac != null) {
      return mac.device(context, expired: widget.expired,
          connect: widget.onConnect, actions: widget.actions);
    }
    final dark = ZhidieColors.isDark(context);
    Widget image = Image.asset('assets/zhidie_hero.png',
        color: dark && !widget.expired ? ZhidieColors.darkWallpaperTint : null,
        colorBlendMode: dark && !widget.expired ? BlendMode.srcATop : null,
        width: double.infinity, height: 240, fit: BoxFit.cover);
    if (widget.expired) {
      image = ColorFiltered(
        colorFilter: const ColorFilter.matrix([
          0.2126, 0.7152, 0.0722, 0, 0,
          0.2126, 0.7152, 0.0722, 0, 0,
          0.2126, 0.7152, 0.0722, 0, 0,
          0, 0, 0, 1, 0,
        ]),
        child: image,
      );
    }
    final glass = zhidieDesktopClient && !widget.expired;
    final foreground = glass ? ZhidieColors.text(context) : Colors.white;
    final label = Row(mainAxisSize: MainAxisSize.min, children: [
      if (zhidieDesktopClient) ...[
        Icon(widget.expired ? Icons.event_busy_rounded : Icons.desktop_windows_outlined,
            size: 20, color: foreground),
        const SizedBox(width: 10),
      ],
      Text(widget.expired ? '已到期，请联系客服' : '进入桌面 →',
          style: TextStyle(
            fontSize: glass ? 17 : 15, letterSpacing: .5,
            color: foreground, fontWeight: FontWeight.w600,
            shadows: glass ? null : zhidieGlassTextShadow,
          )),
    ]);
    return ZhidieFrost(radius: 16,
      child: ClipRRect(
        borderRadius: BorderRadius.circular(15),
        child: Column(mainAxisSize: MainAxisSize.min, children: [
          MouseRegion(
            cursor: widget.expired
                ? SystemMouseCursors.basic : SystemMouseCursors.click,
            onEnter: (_) => setState(() => _hover = true),
            onExit: (_) => setState(() => _hover = false),
            child: SizedBox(
              height: 240,
              child: Stack(fit: StackFit.expand, children: [
                image,
                if (widget.expired) ColoredBox(
                    color: dark ? ZhidieColors.darkExpiredTint : Colors.black26),
                if (_hover && !widget.expired)
                  ColoredBox(color: Colors.white.withOpacity(dark ? .04 : .08)),
                TextButton(
                  onPressed: widget.expired ? null : widget.onConnect,
                  style: TextButton.styleFrom(
                    backgroundBuilder: zhidiePlainButtonLayer,
                    foregroundColor: Colors.white,
                    disabledForegroundColor: Colors.white,
                    padding: EdgeInsets.zero,
                    shape: const RoundedRectangleBorder(),
                  ),
                  child: widget.expired ? label : zhidieHeroGlass(label),
                ),
              ]),
            ),
          ),
          ZhidieFrost(radius: 0,
            child: SizedBox(height: 52, child: widget.actions)),
        ]),
      ),
    );
  }
}

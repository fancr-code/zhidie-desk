import 'package:flutter/material.dart';

import 'zhidie_theme.dart';
import 'zhidie_glass.dart';

class ZhidieShell extends StatelessWidget {
  final Widget sidebar;
  final Widget child;

  const ZhidieShell({Key? key, required this.sidebar, required this.child})
      : super(key: key);

  @override
  Widget build(BuildContext context) => ColoredBox(
        color: ZhidieColors.page(context),
        child: Row(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            SizedBox(width: 200, child: sidebar),
            Expanded(
              child: ClipRRect(
                borderRadius:
                    const BorderRadius.only(topLeft: Radius.circular(14)),
                child: ColoredBox(
                  color: ZhidieColors.line(context),
                  child: Padding(
                    padding: const EdgeInsets.only(top: 1, left: 1),
                    child: ClipRRect(
                      borderRadius: const BorderRadius.only(
                          topLeft: Radius.circular(13)),
                      child: ColoredBox(
                          color: ZhidieColors.panel(context), child: child),
                    ),
                  ),
                ),
              ),
            ),
          ],
        ),
      );
}

class ZhidieSidebarRow extends StatefulWidget {
  final Widget leading;
  final String label;
  final Widget? trailing;
  final bool selected;
  final bool expired;
  final VoidCallback onTap;

  const ZhidieSidebarRow({
    Key? key,
    required this.leading,
    required this.label,
    required this.onTap,
    this.trailing,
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
        child: AnimatedContainer(
          duration: const Duration(milliseconds: 120),
          margin: const EdgeInsets.symmetric(vertical: 3),
          decoration: BoxDecoration(
            color: widget.selected
                ? ZhidieColors.card(context)
                : _hover
                    ? ZhidieColors.card(context).withOpacity(0.6)
                    : Colors.transparent,
            borderRadius: BorderRadius.circular(9),
            boxShadow: widget.selected
                ? ZhidieColors.sidebarShadow(context)
                : null,
          ),
          child: Material(
            type: MaterialType.transparency,
            child: InkWell(
              borderRadius: BorderRadius.circular(9),
              onTap: widget.onTap,
              child: Padding(
                padding:
                    const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
                child: Row(children: [
                  Opacity(opacity: widget.expired ? 0.45 : 1,
                      child: widget.leading),
                  const SizedBox(width: 9),
                  Expanded(
                    child: Text(widget.label,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                          fontSize: 13,
                          fontWeight: widget.selected
                              ? FontWeight.w600 : FontWeight.w400,
                          color: widget.expired
                              ? ZhidieColors.subText(context)
                              : ZhidieColors.text(context),
                        )),
                  ),
                  if (widget.trailing != null) ...[
                    const SizedBox(width: 6),
                    widget.trailing!,
                  ],
                ]),
              ),
            ),
          ),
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
    Widget image = Image.asset('assets/zhidie_hero.png',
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
    return Container(
      decoration: BoxDecoration(
        color: ZhidieColors.card(context),
        borderRadius: BorderRadius.circular(14),
        border: Border.all(color: ZhidieColors.line(context)),
        boxShadow: [BoxShadow(
          color: ZhidieColors.indigo.withOpacity(0.10),
          blurRadius: 28, offset: const Offset(0, 10),
        )],
      ),
      child: ClipRRect(
        borderRadius: BorderRadius.circular(13),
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
                if (_hover && !widget.expired)
                  ColoredBox(color: Colors.white.withOpacity(0.08)),
                TextButton(
                  onPressed: widget.expired ? null : widget.onConnect,
                  style: TextButton.styleFrom(
                    foregroundColor: Colors.white,
                    disabledForegroundColor: Colors.white,
                    padding: EdgeInsets.zero,
                    shape: const RoundedRectangleBorder(),
                  ),
                  child: zhidieHeroGlass(Text(
                      widget.expired ? '已到期，请联系客服' : '进入桌面 →',
                      style: const TextStyle(
                        fontSize: 15, letterSpacing: 1,
                        color: Colors.white, fontWeight: FontWeight.w600,
                        shadows: [Shadow(color: Colors.black38,
                            blurRadius: 8, offset: Offset(0, 2))],
                      ),
                  )),
                ),
              ]),
            ),
          ),
          Container(
            height: 42,
            decoration: BoxDecoration(border: Border(
              top: BorderSide(color: ZhidieColors.actionBorder(context)),
            )),
            child: widget.actions,
          ),
        ]),
      ),
    );
  }
}

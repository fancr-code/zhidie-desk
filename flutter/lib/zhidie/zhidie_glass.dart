import 'dart:math' as math;
import 'dart:ui' show ImageFilter;

import 'package:flutter/material.dart';

import '../desktop/widgets/tabbar_widget.dart' show DesktopTabType;
import 'zhidie_platform.dart';
import 'zhidie_theme.dart';

class ZhidieBackdrop extends StatelessWidget {
  final Widget child;
  const ZhidieBackdrop({Key? key, required this.child}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    final mac = macStyle(context);
    if (mac != null) return ColoredBox(color: mac.page, child: child);
    if (context.dependOnInheritedWidgetOfExactType<_BackdropScope>() != null) {
      return child;
    }
    return _BackdropScope(child: Stack(fit: StackFit.passthrough, children: [
      Positioned.fill(child: RepaintBoundary(child: CustomPaint(
        painter: _BackdropPainter(ZhidieColors.isDark(context))))),
      child,
    ]));
  }
}

class _BackdropScope extends InheritedWidget {
  const _BackdropScope({required Widget child}) : super(child: child);
  @override
  bool updateShouldNotify(_BackdropScope oldWidget) => false;
}

class _BackdropPainter extends CustomPainter {
  final bool dark;
  const _BackdropPainter(this.dark);

  @override
  void paint(Canvas canvas, Size size) {
    if (size.isEmpty) return;
    canvas.drawRect(Offset.zero & size, Paint()..color = dark
        ? ZhidieColors.darkBackground : ZhidieColors.frostBackground);
    final colors = dark ? ZhidieColors.darkBlobs
        : [ZhidieColors.blobMint, ZhidieColors.blobPeriwinkle,
      ZhidieColors.blobTeal, ZhidieColors.blobLavender];
    const centers = [Offset(.06, .12), Offset(.92, .08),
      Offset(.74, .92), Offset(.18, .78)];
    const lightAlpha = [.92, .85, .85, .72];
    const darkAlpha = [.28, .28, .24, .20];
    final radius = math.max(size.width, size.height) * .66;
    for (var i = 0; i < colors.length; i++) {
      final center = Offset(size.width * centers[i].dx, size.height * centers[i].dy);
      final color = colors[i].withOpacity(dark ? darkAlpha[i] : lightAlpha[i]);
      canvas.drawCircle(center, radius, Paint()..shader = RadialGradient(
        colors: [color, color.withOpacity(color.opacity * .48),
          color.withOpacity(0)], stops: const [0, .42, 1],
      ).createShader(Rect.fromCircle(center: center, radius: radius)));
    }
  }

  @override
  bool shouldRepaint(_BackdropPainter oldDelegate) => dark != oldDelegate.dark;
}

class ZhidieFrost extends StatelessWidget {
  final double radius;
  final BorderRadius? borderRadius;
  final List<Color> darkGradient;
  final Widget child;
  const ZhidieFrost({Key? key, required this.radius, required this.child,
    this.borderRadius, this.darkGradient = ZhidieColors.darkCardGlass}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    final mac = macStyle(context);
    if (mac != null) {
      return DecoratedBox(decoration: mac.group,
          child: ClipRRect(borderRadius: BorderRadius.circular(10), child: child));
    }
    final shape = borderRadius ?? BorderRadius.circular(radius);
    final dark = ZhidieColors.isDark(context);
    return DecoratedBox(
      decoration: BoxDecoration(borderRadius: shape, boxShadow: [BoxShadow(
        color: dark ? ZhidieColors.darkShadow : ZhidieColors.ink.withOpacity(.10),
        offset: const Offset(0, 10), blurRadius: 30)]),
      child: ClipRRect(borderRadius: shape,
        child: BackdropFilter(filter: dark ? _darkBlur : _liquidBlur,
          child: CustomPaint(painter: _FrostSheen(dark),
            foregroundPainter: _FrostRim(shape, dark ? .16 : 1.0),
            child: DecoratedBox(decoration: BoxDecoration(
              gradient: _diagonal(150, dark
                  ? darkGradient
                  : [Colors.white.withOpacity(.56), Colors.white.withOpacity(.34)])),
              child: DefaultTextStyle.merge(style: TextStyle(
                color: ZhidieColors.text(context)), child: child)),
          ),
        ),
      ),
    );
  }
}

// A gentle light falling on the top of the glass and a hint of its thickness
// along the bottom edge, both fixed in pixels so large panels don't wash out.
class _FrostSheen extends CustomPainter {
  final bool dark;
  const _FrostSheen(this.dark);

  @override
  void paint(Canvas canvas, Size size) {
    final rect = Offset.zero & size;
    if (rect.isEmpty) return;
    final top = (72 / size.height).clamp(0.0, .45);
    canvas.drawRect(rect, Paint()..shader = LinearGradient(
      begin: Alignment.topCenter, end: Alignment.bottomCenter,
      colors: [Colors.white.withOpacity(dark ? .055 : .30),
        Colors.white.withOpacity(0)],
      stops: [0, top]).createShader(rect));
    if (dark) return;
    final bottom = (1 - 18 / size.height).clamp(.55, 1.0);
    canvas.drawRect(rect, Paint()..shader = LinearGradient(
      begin: Alignment.topCenter, end: Alignment.bottomCenter,
      colors: [ZhidieColors.ink.withOpacity(0), ZhidieColors.ink.withOpacity(.045)],
      stops: [bottom, 1]).createShader(rect));
  }

  @override
  bool shouldRepaint(_FrostSheen oldDelegate) => dark != oldDelegate.dark;
}

// Stacked dark panels must not amplify the wallpaper's saturation.
final ImageFilter _darkBlur = ImageFilter.blur(sigmaX: 24, sigmaY: 24);

// iOS-style material: a heavy blur that also lifts the saturation of what shows
// through, so the backdrop tint reads through the glass instead of washing out.
final ImageFilter _liquidBlur = ImageFilter.compose(
  outer: const ColorFilter.matrix(<double>[
    1.2362, -0.2146, -0.0217, 0, 0,
    -0.0638, 1.0854, -0.0217, 0, 0,
    -0.0638, -0.2146, 1.2783, 0, 0,
    0, 0, 0, 1, 0,
  ]),
  inner: ImageFilter.blur(sigmaX: 24, sigmaY: 24));

class _FrostRim extends CustomPainter {
  final BorderRadius radius;
  final double shine;
  const _FrostRim(this.radius, this.shine);

  @override
  void paint(Canvas canvas, Size size) {
    final rect = Offset.zero & size;
    if (rect.isEmpty) return;
    final rim = radius.toRRect(rect).deflate(.6);
    Color white(double opacity) => Colors.white.withOpacity(opacity * shine);
    // Soft inner glow hugging the edge, like light caught inside the glass:
    // strongest where the light comes in at the top-left.
    canvas.drawRRect(rim, Paint()
      ..style = PaintingStyle.stroke
      ..strokeWidth = 7
      ..maskFilter = const MaskFilter.blur(BlurStyle.normal, 5)
      ..shader = LinearGradient(begin: Alignment.topLeft,
        end: Alignment.bottomRight,
        colors: [white(.42), white(.16), white(.26)],
        stops: const [0, .55, 1]).createShader(rect));
    // Refracted rim: bright at the top-left, dim along the sides, catching light
    // again at the bottom-right.
    canvas.drawRRect(rim, Paint()
      ..style = PaintingStyle.stroke
      ..strokeWidth = 1.2
      ..shader = LinearGradient(begin: Alignment.topLeft,
        end: Alignment.bottomRight,
        colors: [white(.95), white(.30), white(.18), white(.60)],
        stops: const [0, .35, .65, 1]).createShader(rect));
  }

  @override
  bool shouldRepaint(_FrostRim oldDelegate) =>
      radius != oldDelegate.radius || shine != oldDelegate.shine;
}

Widget zhidieWindowBackdrop(DesktopTabType type, Widget child) =>
    zhidieDesktopClient && (type == DesktopTabType.main ||
        (type == DesktopTabType.cm && !zhidieMacClient) ||
        type == DesktopTabType.fileTransfer)
        ? ZhidieBackdrop(child: child) : child;

Widget zhidieSidebarSurface(BuildContext context, bool selected, bool hover,
    Widget child) {
  final mac = macStyle(context);
  if (mac != null) {
    return DecoratedBox(decoration: BoxDecoration(
        color: selected ? mac.selection : hover ? mac.hover : Colors.transparent,
        borderRadius: ZhidieMacStyle.controlRadius), child: child);
  }
  return selected ? ZhidieFrost(radius: 18,
        child: ColoredBox(color: ZhidieColors.isDark(context)
            ? ZhidieColors.darkSelected.withOpacity(.88)
            : ZhidieColors.accent(context).withOpacity(.12),
            child: child))
    : DecoratedBox(decoration: BoxDecoration(
        color: hover ? (ZhidieColors.isDark(context)
            ? ZhidieColors.darkHover : Colors.white.withOpacity(.25))
            : Colors.transparent,
        borderRadius: BorderRadius.circular(18)), child: child);
}

const zhidieGlassTextShadow = [
  Shadow(color: Color(0x66000000), blurRadius: 6, offset: Offset(0, 1)),
];

Widget zhidieHeroGlass(Widget child) => !zhidieDesktopClient ? child : ZhidieFrost(
    radius: 28,
    child: Builder(builder: (context) => Container(
      color: ZhidieColors.isDark(context)
          ? ZhidieColors.darkBackground.withOpacity(.55)
          : ZhidieColors.card(context).withOpacity(.52),
      padding: const EdgeInsets.symmetric(vertical: 14, horizontal: 28),
      child: child)));

LinearGradient _diagonal(double degrees, List<Color> colors,
    {List<double>? stops}) {
  final angle = degrees * math.pi / 180;
  final direction = Alignment(math.sin(angle), -math.cos(angle));
  return LinearGradient(
    begin: Alignment(-direction.x, -direction.y),
    end: direction,
    colors: colors,
    stops: stops,
  );
}

enum ZhidieGlassRole { panel, toolbar, status }

class ZhidieGlass extends StatelessWidget {
  final ZhidieGlassRole role;
  final double radius;
  final Widget child;
  final Color? tint;
  final bool light;

  const ZhidieGlass({Key? key, required this.radius, required this.child,
    this.tint, this.light = false, this.role = ZhidieGlassRole.panel}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    final mac = macStyle(context);
    if (mac != null) {
      if (role == ZhidieGlassRole.status) return child;
      return mac.floatingPanel(child, toolbar: role == ZhidieGlassRole.toolbar);
    }
    final dark = ZhidieColors.isDark(context);
    return DecoratedBox(
    decoration: BoxDecoration(
      borderRadius: BorderRadius.circular(radius),
      boxShadow: const [BoxShadow(color: Color(0x52000000),
        offset: Offset(0, 16), blurRadius: 40)],
    ),
    child: ClipRRect(
      borderRadius: BorderRadius.circular(radius),
      child: BackdropFilter(
        filter: ImageFilter.blur(sigmaX: 10, sigmaY: 10),
        child: CustomPaint(
          foregroundPainter: _GlassRim(radius, dark),
          child: ColoredBox(color: tint ?? Colors.transparent, child: DecoratedBox(
            decoration: BoxDecoration(
              gradient: _diagonal(135, dark
                ? [Colors.white.withOpacity(.06), Colors.transparent, Colors.white.withOpacity(.03)]
                : light
                ? const [Color(0x9EFFFFFF), Color(0x61FFFFFF), Color(0x80FFFFFF)]
                : const [Color(0x33FFFFFF), Color(0x0DFFFFFF), Color(0x1AFFFFFF)],
                stops: const [0, .55, 1])),
            child: DecoratedBox(
              decoration: BoxDecoration(gradient: _diagonal(118, dark ? [
                Colors.white.withOpacity(.07), Colors.white.withOpacity(.02), Colors.transparent,
                Colors.transparent, Colors.white.withOpacity(.02), Colors.transparent,
              ] : const [
                Color(0x80FFFFFF), Color(0x1AFFFFFF), Colors.transparent,
                Colors.transparent, Color(0x1FFFFFFF), Colors.transparent,
              ], stops: const [0, .18, .34, .72, .88, 1])),
              child: DefaultTextStyle.merge(
                style: TextStyle(color: dark ? ZhidieColors.darkText
                    : light ? ZhidieColors.ink : Colors.white,
                  shadows: light ? const [] : zhidieGlassTextShadow),
                child: child,
              ),
            ),
          )),
        ),
      ),
    ),
    );
  }
}

class _GlassRim extends CustomPainter {
  final double radius;
  final bool dark;
  const _GlassRim(this.radius, this.dark);

  @override
  void paint(Canvas canvas, Size size) {
    final rect = (Offset.zero & size).deflate(.75);
    if (rect.isEmpty) return;
    final paint = Paint()
      ..style = PaintingStyle.stroke
      ..strokeWidth = 1.5
      ..shader = LinearGradient(begin: Alignment.topLeft,
        end: Alignment.bottomRight, colors: dark
            ? [Colors.white.withOpacity(.20), Colors.white.withOpacity(.08),
                Colors.white.withOpacity(.06), Colors.white.withOpacity(.14)]
            : const [Color(0xE6FFFFFF),
          Color(0x26FFFFFF), Color(0x0DFFFFFF), Color(0x99FFFFFF)],
        stops: const [0, .32, .65, 1]).createShader(rect);
    canvas.drawRRect(RRect.fromRectAndRadius(rect,
      Radius.circular(math.max(0.0, radius - .75))), paint);
  }

  @override
  bool shouldRepaint(_GlassRim oldDelegate) =>
      radius != oldDelegate.radius || dark != oldDelegate.dark;
}

class ZhidieGlassCircleButton extends StatefulWidget {
  final IconData icon;
  final String label;
  final bool on;
  final VoidCallback? onTap;
  final double diameter;
  final bool showLabel;

  const ZhidieGlassCircleButton({Key? key, required this.icon,
    required this.label, required this.on, required this.onTap,
    this.diameter = 50, this.showLabel = true}) : super(key: key);

  @override
  State<ZhidieGlassCircleButton> createState() => _GlassCircleButtonState();
}

class _GlassCircleButtonState extends State<ZhidieGlassCircleButton> {
  bool _hover = false;

  @override
  Widget build(BuildContext context) {
    final mac = macStyle(context);
    if (mac != null) {
      return Column(mainAxisSize: MainAxisSize.min, children: [
        mac.toolButton(tooltip: widget.label, onPressed: widget.onTap,
            selected: widget.on, icon: widget.icon, size: widget.showLabel ? 38 : widget.diameter),
        if (widget.showLabel) ...[
          const SizedBox(height: 5),
          FittedBox(fit: BoxFit.scaleDown, child: Text(widget.label,
              maxLines: 1, style: TextStyle(fontSize: 11, color: mac.secondary))),
        ],
      ]);
    }
    final dark = ZhidieColors.isDark(context);
    return Tooltip(
    message: widget.label,
    child: MouseRegion(
      onEnter: (_) => setState(() => _hover = true),
      onExit: (_) => setState(() => _hover = false),
      child: Column(mainAxisSize: MainAxisSize.min, children: [
        DecoratedBox(
          decoration: BoxDecoration(shape: BoxShape.circle,
            color: dark ? (widget.on ? ZhidieColors.darkSelected : ZhidieColors.darkInput)
                : widget.on ? null : const Color(0x3813243F),
            gradient: widget.on && !dark ? const RadialGradient(
              center: Alignment.topLeft, radius: 1.3,
              colors: [Colors.white, Color(0xFFEEF6F3)]) : null,
            boxShadow: widget.on ? const [BoxShadow(color: Color(0x33000000),
              offset: Offset(0, 4), blurRadius: 10)] : null),
          child: CustomPaint(
            foregroundPainter: _GlassRim(widget.diameter / 2, dark),
            child: SizedBox(width: widget.diameter, height: widget.diameter,
              child: IconButton(
                tooltip: null,
                padding: EdgeInsets.zero,
                style: IconButton.styleFrom(
                  backgroundColor: _hover ? Colors.white.withOpacity(.06)
                      : Colors.transparent,
                  foregroundColor: dark
                      ? (widget.on ? ZhidieColors.darkAccent : ZhidieColors.darkText)
                      : widget.on ? const Color(0xFF1F6F5F) : Colors.white,
                  disabledForegroundColor: Colors.white38,
                  shape: const CircleBorder()).copyWith(
                    overlayColor: const MaterialStatePropertyAll(Colors.transparent)),
                onPressed: widget.onTap,
                icon: Icon(widget.icon, size: widget.diameter == 30 ? 17 : 22),
              ),
            ),
          ),
        ),
        if (widget.showLabel) ...[
          const SizedBox(height: 7),
          FittedBox(fit: BoxFit.scaleDown, child: Text(widget.label,
            maxLines: 1, style: TextStyle(fontSize: 11,
              color: dark ? ZhidieColors.darkSecondary : const Color(0xE0FFFFFF),
              shadows: zhidieGlassTextShadow))),
        ],
      ]),
    ),
    );
  }
}

class ZhidieGlassSegmented extends StatelessWidget {
  final List<String> options;
  final int selected;
  final ValueChanged<int> onChanged;

  const ZhidieGlassSegmented({Key? key, required this.options,
    required this.selected, required this.onChanged}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    final mac = macStyle(context);
    if (mac != null) return mac.segments(options, selected, onChanged);
    final dark = ZhidieColors.isDark(context);
    return Container(
    padding: const EdgeInsets.all(3),
    decoration: BoxDecoration(color: dark ? ZhidieColors.darkInput : const Color(0x3313243F),
      borderRadius: BorderRadius.circular(15),
      border: Border.all(color: const Color(0x20000000))),
    child: Stack(children: [
      Positioned.fill(child: IgnorePointer(child: DecoratedBox(
        decoration: BoxDecoration(borderRadius: BorderRadius.circular(12),
          gradient: const LinearGradient(begin: Alignment.topCenter,
            end: Alignment.bottomCenter, colors: [Color(0x26000000),
              Colors.transparent], stops: [0, .28]))))),
      Row(children: List.generate(options.length, (i) => Expanded(
        child: DecoratedBox(
          decoration: BoxDecoration(
            color: selected == i
                ? (dark ? ZhidieColors.darkSelected : const Color(0xEBFFFFFF)) : Colors.transparent,
            borderRadius: BorderRadius.circular(12),
            boxShadow: selected == i ? const [BoxShadow(
              color: Color(0x26000000), blurRadius: 6, offset: Offset(0, 2))]
                : null),
          child: TextButton(
            style: TextButton.styleFrom(minimumSize: const Size(0, 32),
              backgroundBuilder: zhidiePlainButtonLayer,
              padding: const EdgeInsets.symmetric(horizontal: 2, vertical: 7),
              foregroundColor: dark
                  ? (selected == i ? ZhidieColors.darkText : ZhidieColors.darkSecondary)
                  : selected == i ? ZhidieColors.ink : const Color(0xD1FFFFFF),
              textStyle: TextStyle(fontSize: 12,
                fontWeight: selected == i ? FontWeight.w600 : FontWeight.w400)),
            onPressed: () => onChanged(i),
            child: Text(options[i], maxLines: 1),
          ),
        ),
      ))),
    ]),
    );
  }
}

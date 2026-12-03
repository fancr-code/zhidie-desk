import 'dart:math' as math;
import 'dart:ui' show ImageFilter;

import 'package:flutter/material.dart';

import '../common.dart' show isWindows;
import 'zhidie_theme.dart';

const zhidieGlassTextShadow = [
  Shadow(color: Color(0x66000000), blurRadius: 6, offset: Offset(0, 1)),
];

Widget zhidieHeroGlass(Widget child) => !isWindows ? child : ZhidieGlass(
  radius: 22,
  child: Padding(padding: const EdgeInsets.symmetric(vertical: 10, horizontal: 22),
    child: child));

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

class ZhidieGlass extends StatelessWidget {
  final double radius;
  final Widget child;
  final Color? tint;

  const ZhidieGlass({Key? key, required this.radius, required this.child,
    this.tint}) : super(key: key);

  @override
  Widget build(BuildContext context) => DecoratedBox(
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
          foregroundPainter: _GlassRim(radius),
          child: ColoredBox(color: tint ?? Colors.transparent, child: DecoratedBox(
            decoration: BoxDecoration(
              gradient: _diagonal(135, const [Color(0x33FFFFFF),
                Color(0x0DFFFFFF), Color(0x1AFFFFFF)], stops: const [0, .55, 1])),
            child: DecoratedBox(
              decoration: BoxDecoration(gradient: _diagonal(118, const [
                Color(0x80FFFFFF), Color(0x1AFFFFFF), Colors.transparent,
                Colors.transparent, Color(0x1FFFFFFF), Colors.transparent,
              ], stops: const [0, .18, .34, .72, .88, 1])),
              child: DefaultTextStyle.merge(
                style: const TextStyle(color: Colors.white,
                  shadows: zhidieGlassTextShadow),
                child: child,
              ),
            ),
          )),
        ),
      ),
    ),
  );
}

class _GlassRim extends CustomPainter {
  final double radius;
  const _GlassRim(this.radius);

  @override
  void paint(Canvas canvas, Size size) {
    final rect = (Offset.zero & size).deflate(.75);
    if (rect.isEmpty) return;
    final paint = Paint()
      ..style = PaintingStyle.stroke
      ..strokeWidth = 1.5
      ..shader = const LinearGradient(begin: Alignment.topLeft,
        end: Alignment.bottomRight, colors: [Color(0xE6FFFFFF),
          Color(0x26FFFFFF), Color(0x0DFFFFFF), Color(0x99FFFFFF)],
        stops: [0, .32, .65, 1]).createShader(rect);
    canvas.drawRRect(RRect.fromRectAndRadius(rect,
      Radius.circular(math.max(0.0, radius - .75))), paint);
  }

  @override
  bool shouldRepaint(_GlassRim oldDelegate) => radius != oldDelegate.radius;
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
  Widget build(BuildContext context) => Tooltip(
    message: widget.label,
    child: MouseRegion(
      onEnter: (_) => setState(() => _hover = true),
      onExit: (_) => setState(() => _hover = false),
      child: Column(mainAxisSize: MainAxisSize.min, children: [
        DecoratedBox(
          decoration: BoxDecoration(shape: BoxShape.circle,
            color: widget.on ? null : const Color(0x3813243F),
            gradient: widget.on ? const RadialGradient(
              center: Alignment.topLeft, radius: 1.3,
              colors: [Colors.white, Color(0xFFEEF6F3)]) : null,
            boxShadow: widget.on ? const [BoxShadow(color: Color(0x33000000),
              offset: Offset(0, 4), blurRadius: 10)] : null),
          child: CustomPaint(
            foregroundPainter: _GlassRim(widget.diameter / 2),
            child: SizedBox(width: widget.diameter, height: widget.diameter,
              child: IconButton(
                tooltip: null,
                padding: EdgeInsets.zero,
                style: IconButton.styleFrom(
                  backgroundColor: _hover ? Colors.white.withOpacity(.06)
                      : Colors.transparent,
                  foregroundColor: widget.on ? const Color(0xFF1F6F5F)
                      : Colors.white,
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
            maxLines: 1, style: const TextStyle(fontSize: 11,
              color: Color(0xE0FFFFFF), shadows: zhidieGlassTextShadow))),
        ],
      ]),
    ),
  );
}

class ZhidieGlassSegmented extends StatelessWidget {
  final List<String> options;
  final int selected;
  final ValueChanged<int> onChanged;

  const ZhidieGlassSegmented({Key? key, required this.options,
    required this.selected, required this.onChanged}) : super(key: key);

  @override
  Widget build(BuildContext context) => Container(
    padding: const EdgeInsets.all(3),
    decoration: BoxDecoration(color: const Color(0x3313243F),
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
            color: selected == i ? const Color(0xEBFFFFFF) : Colors.transparent,
            borderRadius: BorderRadius.circular(12),
            boxShadow: selected == i ? const [BoxShadow(
              color: Color(0x26000000), blurRadius: 6, offset: Offset(0, 2))]
                : null),
          child: TextButton(
            style: TextButton.styleFrom(minimumSize: const Size(0, 32),
              padding: const EdgeInsets.symmetric(horizontal: 2, vertical: 7),
              foregroundColor: selected == i ? ZhidieColors.ink
                  : const Color(0xD1FFFFFF),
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

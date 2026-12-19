import 'package:flutter/material.dart';

// The look: soft glass over a warm glow. Behind everything is a quiet peach
// gradient with blurred orange light in the corners (charcoal with embers in
// the dark theme). Everything else is a frosted pane lying on it: translucent,
// thinly rimmed with light, softly shadowed, generously rounded. The orange
// and browns still come from the sunset photograph: orange is what is yours
// (your messages, the main action, unread counts, the tab you are on), and
// dark cloud brown sits on it as text because white would not be readable.
// On a desktop window the panes float side by side: rail, list, conversation;
// on a phone it is one screen at a time.
const displayFont = 'Segoe UI Variable Display'; // Windows 11; elsewhere the system face is used
const displayFallback = ['Segoe UI Variable', 'Segoe UI', 'Roboto'];
const onlineGreen = Color(0xFF1E9E61);
// A softened sunset, for the welcome screen.
const sunset = [Color(0xFFE2682B), Color(0xFFEF7E32), Color(0xFFF59743), Color(0xFFFBC68C)];

/// Windows from this width up get the desktop layout.
bool isWide(BuildContext context) => MediaQuery.sizeOf(context).width >= 900;

/// The heavier, tighter face used for names, titles and headings.
TextStyle display(double size, {Color? color, FontWeight weight = FontWeight.w700}) => TextStyle(
      fontFamily: displayFont,
      fontFamilyFallback: displayFallback,
      fontSize: size,
      fontWeight: weight,
      height: 1.15,
      letterSpacing: size >= 28 ? -size * .028 : -size * .012,
      color: color,
    );

/// The fill of anything that is yours: sun gold running into sky orange.
LinearGradient yoursGradient(BuildContext context) {
  final dark = Theme.of(context).brightness == Brightness.dark;
  return LinearGradient(
    begin: Alignment.topLeft,
    end: Alignment.bottomRight,
    colors: dark ? const [Color(0xFFF59743), Color(0xFFE5672A)] : const [Color(0xFFF9A655), Color(0xFFEE7029)],
  );
}

/// A frosted pane: translucent fill, a thin rim of light, a soft shadow under it.
BoxDecoration glassBox(BuildContext context, {double radius = 24, bool faint = false}) {
  final dark = Theme.of(context).brightness == Brightness.dark;
  final fill = dark ? (faint ? const Color(0x0AFFFFFF) : const Color(0x14FFFFFF)) : (faint ? const Color(0x66FFFFFF) : const Color(0xA6FFFFFF));
  return BoxDecoration(
    color: fill,
    borderRadius: BorderRadius.circular(radius),
    border: Border.all(color: dark ? const Color(0x1FFFFFFF) : const Color(0xD9FFFFFF)),
    boxShadow: [
      BoxShadow(
        color: dark ? const Color(0x59000000) : const Color(0x1F9A4A14),
        blurRadius: 32,
        spreadRadius: -16,
        offset: const Offset(0, 18),
      ),
    ],
  );
}

/// A frosted pane with its content clipped to the rounded corners.
class Glass extends StatelessWidget {
  const Glass({super.key, required this.child, this.radius = 24, this.faint = false});
  final Widget child;
  final double radius;

  /// A lighter pane, for large areas such as the conversation.
  final bool faint;
  @override
  Widget build(BuildContext context) => DecoratedBox(
        decoration: glassBox(context, radius: radius, faint: faint),
        child: ClipRRect(
          borderRadius: BorderRadius.circular(radius),
          child: Material(type: MaterialType.transparency, child: child),
        ),
      );
}

/// The glow every screen lies on.
class Backdrop extends StatelessWidget {
  const Backdrop({super.key, required this.child});
  final Widget child;
  @override
  Widget build(BuildContext context) => RepaintBoundary(
        child: CustomPaint(
          painter: _BackdropPainter(Theme.of(context).brightness == Brightness.dark),
          child: child,
        ),
      );
}

class _BackdropPainter extends CustomPainter {
  _BackdropPainter(this.dark);
  final bool dark;
  @override
  void paint(Canvas canvas, Size size) {
    final all = Offset.zero & size;
    canvas.drawRect(
      all,
      Paint()
        ..shader = LinearGradient(
          begin: Alignment.topLeft,
          end: Alignment.bottomRight,
          colors: dark
              ? const [Color(0xFF1D1816), Color(0xFF191413), Color(0xFF211611)]
              : const [Color(0xFFFFF8F0), Color(0xFFFFEEDC), Color(0xFFFFE0C4)],
        ).createShader(all),
    );
    // Pools of light, like a lamp behind frosted glass.
    void glow(double x, double y, double r, Color color) {
      final c = Offset(size.width * x, size.height * y);
      final radius = size.longestSide * r;
      canvas.drawCircle(
        c,
        radius,
        Paint()..shader = RadialGradient(colors: [color, color.withValues(alpha: 0)]).createShader(Rect.fromCircle(center: c, radius: radius)),
      );
    }

    if (dark) {
      glow(.9, .02, .55, const Color(0x52EA7028));
      glow(.04, 1, .5, const Color(0x47B64415));
      glow(.5, .55, .32, const Color(0x12F59743));
    } else {
      glow(.9, .04, .55, const Color(0x9EFFB067));
      glow(.04, 1, .5, const Color(0x70FF9E6E));
      glow(.45, .5, .38, const Color(0x80FFFFFF));
    }
  }

  @override
  bool shouldRepaint(_BackdropPainter old) => old.dark != dark;
}

/// Every screen brings its own glow and fades in over the one before.
class _SoftTransitions extends PageTransitionsBuilder {
  const _SoftTransitions();
  @override
  Widget buildTransitions<T>(PageRoute<T> route, BuildContext context, Animation<double> animation,
          Animation<double> secondaryAnimation, Widget child) =>
      FadeTransition(opacity: CurvedAnimation(parent: animation, curve: Curves.easeOut), child: Backdrop(child: child));
}

ThemeData buildTheme(Brightness b) {
  final dark = b == Brightness.dark;
  final paper = dark ? const Color(0xFF1B1614) : const Color(0xFFFFF1E2); // the glow, as one flat colour
  final sheet = dark ? const Color(0xFF2B221E) : const Color(0xFFFFF9F2); // opaque: menus, dialogs, their messages
  final glass = dark ? const Color(0x14FFFFFF) : const Color(0xA6FFFFFF); // frosted panes
  final field = dark ? const Color(0x1AFFFFFF) : const Color(0xD9FFFFFF); // text boxes
  final well = dark ? const Color(0x14FFFFFF) : const Color(0x146D311F); // recessed areas
  final ink = dark ? const Color(0xFFFBEFE6) : const Color(0xFF33211A);
  final mut = dark ? const Color(0xFFC2AB9F) : const Color(0xFF7A5F54);
  final line = dark ? const Color(0x1FFFFFFF) : const Color(0x246D311F);
  final orange = dark ? const Color(0xFFF08235) : const Color(0xFFEF7A2D); // fills, cloud brown on top
  final orangeText = dark ? const Color(0xFFF7A45A) : const Color(0xFFA8420F); // orange as text or icon
  final orangeSoft = dark ? const Color(0x3DF08235) : const Color(0xFFFFE0C6);
  const onOrange = Color(0xFF2A1206);
  final infoText = dark ? const Color(0xFFF7A45A) : const Color(0xFF8A4A1C);
  final infoSoft = dark ? const Color(0x24F59743) : const Color(0xB3FFE8CB);
  final bad = dark ? const Color(0xFFFF8A7A) : const Color(0xFFB3261E);
  final scheme = ColorScheme(
    brightness: b,
    primary: orange,
    onPrimary: onOrange,
    primaryContainer: orangeSoft,
    onPrimaryContainer: ink,
    secondary: orangeText,
    onSecondary: dark ? onOrange : Colors.white,
    secondaryContainer: orangeSoft,
    onSecondaryContainer: ink,
    tertiary: infoText,
    onTertiary: paper,
    tertiaryContainer: infoSoft,
    onTertiaryContainer: ink,
    error: bad,
    onError: dark ? onOrange : Colors.white,
    surface: paper,
    onSurface: ink,
    onSurfaceVariant: mut,
    surfaceContainerLowest: sheet,
    surfaceContainerLow: sheet,
    surfaceContainer: glass,
    surfaceContainerHigh: sheet,
    surfaceContainerHighest: well,
    outline: line,
    outlineVariant: line,
    surfaceTint: Colors.transparent,
  );
  const pill = StadiumBorder();
  OutlineInputBorder ring(Color color, [double width = 1]) =>
      OutlineInputBorder(borderRadius: BorderRadius.circular(16), borderSide: BorderSide(color: color, width: width));
  TextStyle navLabel(Set<WidgetState> s) => s.contains(WidgetState.selected)
      ? TextStyle(fontSize: 12, fontWeight: FontWeight.w700, color: ink)
      : TextStyle(fontSize: 12, fontWeight: FontWeight.w500, color: mut);
  return ThemeData(
    useMaterial3: true,
    colorScheme: scheme,
    scaffoldBackgroundColor: Colors.transparent, // the glow shows through
    pageTransitionsTheme: PageTransitionsTheme(builders: {for (final p in TargetPlatform.values) p: const _SoftTransitions()}),
    canvasColor: sheet,
    // Material's default tracking is too loose for a desktop window.
    textTheme: const TextTheme(
      bodyLarge: TextStyle(letterSpacing: 0),
      bodyMedium: TextStyle(letterSpacing: 0),
      bodySmall: TextStyle(letterSpacing: 0),
      titleMedium: TextStyle(letterSpacing: 0),
      labelLarge: TextStyle(letterSpacing: 0),
    ),
    appBarTheme: AppBarTheme(
      backgroundColor: Colors.transparent,
      foregroundColor: ink,
      elevation: 0,
      scrolledUnderElevation: 0,
      centerTitle: false,
      titleTextStyle: display(22, color: ink),
    ),
    dividerTheme: DividerThemeData(color: line, thickness: 1, space: 1),
    inputDecorationTheme: InputDecorationTheme(
      filled: true,
      fillColor: field,
      contentPadding: const EdgeInsets.symmetric(horizontal: 16, vertical: 14),
      border: ring(line),
      enabledBorder: ring(line),
      disabledBorder: ring(line),
      focusedBorder: ring(orangeText, 1.6),
      errorBorder: ring(bad),
      focusedErrorBorder: ring(bad, 1.6),
      hintStyle: TextStyle(color: mut),
      floatingLabelStyle: TextStyle(color: orangeText),
    ),
    filledButtonTheme: FilledButtonThemeData(
      style: FilledButton.styleFrom(
        minimumSize: const Size(0, 50),
        padding: const EdgeInsets.symmetric(horizontal: 26),
        shape: pill,
        textStyle: const TextStyle(fontWeight: FontWeight.w600, fontSize: 15),
      ).copyWith(
        // The main action glows a little, unless it is switched off.
        shadowColor: WidgetStatePropertyAll(orange.withValues(alpha: .6)),
        elevation: WidgetStateProperty.resolveWith((s) => s.contains(WidgetState.disabled) ? 0 : 5),
      ),
    ),
    textButtonTheme: TextButtonThemeData(
      style: TextButton.styleFrom(
        foregroundColor: orangeText,
        shape: pill,
        textStyle: const TextStyle(fontWeight: FontWeight.w600, fontSize: 14),
      ),
    ),
    // Second-rank actions are quiet: ink on the page with a thin ring.
    outlinedButtonTheme: OutlinedButtonThemeData(
      style: OutlinedButton.styleFrom(
        foregroundColor: ink,
        minimumSize: const Size(0, 44),
        padding: const EdgeInsets.symmetric(horizontal: 22),
        backgroundColor: glass,
        side: BorderSide(color: line, width: 1.2),
        shape: pill,
        textStyle: const TextStyle(fontWeight: FontWeight.w600, fontSize: 14),
      ),
    ),
    floatingActionButtonTheme: FloatingActionButtonThemeData(
      backgroundColor: orange,
      foregroundColor: onOrange,
      elevation: 0,
      focusElevation: 0,
      hoverElevation: 0,
      highlightElevation: 0,
      shape: pill,
      extendedPadding: const EdgeInsets.symmetric(horizontal: 22),
      extendedTextStyle: const TextStyle(fontWeight: FontWeight.w600, fontSize: 15),
    ),
    navigationBarTheme: NavigationBarThemeData(
      backgroundColor: glass,
      indicatorColor: orangeSoft,
      elevation: 0,
      height: 68,
      labelTextStyle: WidgetStateProperty.resolveWith(navLabel),
      iconTheme: WidgetStateProperty.resolveWith(
          (s) => IconThemeData(color: s.contains(WidgetState.selected) ? ink : mut)),
    ),
    navigationRailTheme: NavigationRailThemeData(
      backgroundColor: glass,
      indicatorColor: orangeSoft,
      elevation: 0,
      selectedIconTheme: IconThemeData(color: ink),
      unselectedIconTheme: IconThemeData(color: mut),
      selectedLabelTextStyle: navLabel({WidgetState.selected}),
      unselectedLabelTextStyle: navLabel({}),
    ),
    listTileTheme: ListTileThemeData(
      iconColor: mut,
      titleTextStyle: TextStyle(color: ink, fontSize: 15, fontWeight: FontWeight.w600, letterSpacing: 0),
      subtitleTextStyle: TextStyle(color: mut, fontSize: 13.5, height: 1.35, letterSpacing: 0),
    ),
    dialogTheme: DialogThemeData(
      backgroundColor: sheet,
      shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(28)),
      titleTextStyle: display(22, color: ink),
    ),
    bottomSheetTheme: BottomSheetThemeData(
      backgroundColor: sheet,
      shape: const RoundedRectangleBorder(borderRadius: BorderRadius.vertical(top: Radius.circular(28))),
    ),
    popupMenuTheme: PopupMenuThemeData(color: sheet, shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(18))),
    snackBarTheme: SnackBarThemeData(
      behavior: SnackBarBehavior.floating,
      backgroundColor: ink,
      contentTextStyle: TextStyle(color: dark ? const Color(0xFF33211A) : const Color(0xFFFFF1E2), fontSize: 14, height: 1.35),
      shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(18)),
    ),
    switchTheme: SwitchThemeData(
      thumbColor: WidgetStateProperty.resolveWith((s) => s.contains(WidgetState.selected) ? onOrange : mut),
      trackColor: WidgetStateProperty.resolveWith((s) => s.contains(WidgetState.selected) ? orange : well),
      trackOutlineColor: WidgetStateProperty.resolveWith((s) => s.contains(WidgetState.selected) ? Colors.transparent : line),
    ),
    checkboxTheme: CheckboxThemeData(shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(5))),
    segmentedButtonTheme: SegmentedButtonThemeData(
      style: SegmentedButton.styleFrom(
        foregroundColor: mut,
        selectedForegroundColor: ink,
        selectedBackgroundColor: orangeSoft,
        side: BorderSide(color: line),
        shape: pill,
      ),
    ),
    tooltipTheme: TooltipThemeData(
      decoration: BoxDecoration(color: ink, borderRadius: BorderRadius.circular(8)),
      textStyle: TextStyle(color: paper, fontSize: 12),
    ),
    textSelectionTheme:
        TextSelectionThemeData(cursorColor: orangeText, selectionColor: orange.withValues(alpha: .3), selectionHandleColor: orange),
    progressIndicatorTheme: ProgressIndicatorThemeData(color: orange, linearTrackColor: line),
  );
}

/// The app's mark: two devices and the line between them, with nothing in the
/// middle. The orange end is yours.
class DirectMark extends StatelessWidget {
  const DirectMark({super.key, this.width = 64, this.you, this.ink});
  final double width;

  /// Colours of your end and of the line and far end; the theme's by default.
  final Color? you, ink;
  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    return ExcludeSemantics(
        child: CustomPaint(size: Size(width, width * .3), painter: _MarkPainter(you ?? c.primary, ink ?? c.onSurface)));
  }
}

class _MarkPainter extends CustomPainter {
  _MarkPainter(this.you, this.ink);
  final Color you, ink;
  @override
  void paint(Canvas canvas, Size size) {
    final r = size.height / 2;
    // Drawn like the app icon: o-o, two rings and the line between them.
    final w = size.height * .24;
    Paint ring(Color c) => Paint()
      ..color = c
      ..style = PaintingStyle.stroke
      ..strokeWidth = w;
    canvas.drawLine(Offset(r * 2 - w / 2, r), Offset(size.width - r * 2 + w / 2, r), Paint()
      ..color = ink
      ..strokeWidth = w);
    canvas.drawCircle(Offset(r, r), r - w / 2, ring(you));
    canvas.drawCircle(Offset(size.width - r, r), r - w / 2, ring(ink));
  }

  @override
  bool shouldRepaint(_MarkPainter old) => old.you != you || old.ink != ink;
}

import 'package:material_ui/material_ui.dart';

const ink = Color(0xff12233b);
const muted = Color(0xff566a80);
const ocean = Color(0xff056b62);
const mint = Color(0xff78efc7);
const border = Color(0xffd9e2e9);
const paper = Color(0xfff5f8fa);

ThemeData deskTheme() {
  const corners = BorderRadius.all(Radius.circular(10));
  const shape = RoundedRectangleBorder(borderRadius: corners);
  return ThemeData(
    useMaterial3: true,
    colorScheme: ColorScheme.fromSeed(
      seedColor: ocean,
      primary: ocean,
      surface: Colors.white,
      onSurface: ink,
    ),
    scaffoldBackgroundColor: paper,
    fontFamilyFallback: const [
      'PingFang SC',
      'Microsoft YaHei UI',
      'Noto Sans CJK SC',
      'sans-serif',
    ],
    dividerColor: border,
    splashFactory: NoSplash.splashFactory,
    inputDecorationTheme: const InputDecorationThemeData(
      filled: true,
      fillColor: Colors.white,
      prefixIconColor: muted,
      hintStyle: TextStyle(
        color: Color(0xff8091a3),
        fontWeight: FontWeight.w400,
        fontSize: 14,
      ),
      contentPadding: EdgeInsets.symmetric(horizontal: 14, vertical: 15),
      enabledBorder: OutlineInputBorder(
        borderRadius: corners,
        borderSide: BorderSide(color: border),
      ),
      focusedBorder: OutlineInputBorder(
        borderRadius: corners,
        borderSide: BorderSide(color: ocean, width: 1.5),
      ),
      border: OutlineInputBorder(borderRadius: corners),
    ),
    filledButtonTheme: FilledButtonThemeData(
      style: FilledButton.styleFrom(
        shape: shape,
        minimumSize: const Size(72, 40),
        padding: const EdgeInsets.symmetric(horizontal: 18),
      ),
    ),
    outlinedButtonTheme: OutlinedButtonThemeData(
      style: OutlinedButton.styleFrom(
        shape: shape,
        minimumSize: const Size(72, 40),
        side: const BorderSide(color: border),
      ),
    ),
  );
}

class Brand extends StatelessWidget {
  const Brand({super.key, this.dark = true});
  final bool dark;
  @override
  Widget build(BuildContext context) => Row(
    mainAxisSize: MainAxisSize.min,
    children: [
      Container(
        width: 34,
        height: 34,
        decoration: BoxDecoration(
          color: dark ? mint : ocean,
          borderRadius: BorderRadius.circular(10),
        ),
        child: Icon(
          Icons.devices_other_rounded,
          size: 23,
          color: dark ? ink : Colors.white,
        ),
      ),
      const SizedBox(width: 10),
      Text(
        'Desk',
        style: TextStyle(
          fontSize: 26,
          letterSpacing: -.9,
          fontWeight: FontWeight.w700,
          color: dark ? Colors.white : ink,
        ),
      ),
    ],
  );
}

class Notice extends StatelessWidget {
  const Notice(this.text, {super.key});
  final String text;
  @override
  Widget build(BuildContext context) => Container(
    padding: const EdgeInsets.all(12),
    decoration: BoxDecoration(
      color: const Color(0xfffff3e4),
      borderRadius: BorderRadius.circular(10),
    ),
    child: Row(
      children: [
        const Icon(
          Icons.info_outline_rounded,
          color: Color(0xff894018),
          size: 18,
        ),
        const SizedBox(width: 8),
        Expanded(
          child: Text(
            text,
            style: const TextStyle(color: Color(0xff783812), fontSize: 13),
          ),
        ),
      ],
    ),
  );
}

class FieldLabel extends StatelessWidget {
  const FieldLabel(this.label, {super.key});
  final String label;
  @override
  Widget build(BuildContext context) => Padding(
    padding: const EdgeInsets.only(bottom: 7),
    child: Text(
      label,
      style: const TextStyle(fontWeight: FontWeight.w600, fontSize: 13),
    ),
  );
}

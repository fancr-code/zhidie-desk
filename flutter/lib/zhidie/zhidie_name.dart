// Kept free of imports so common.dart can use it without pulling in UI code.

const String kZhidieProductName = '知迭云电脑';
const String kZhidieInternalAppName = 'ZhidieDesk';

/// Swaps the internal APP_NAME for the product name in user-visible text.
String zhidieBrandText(String text) {
  if (!text.contains(kZhidieInternalAppName)) return text;
  return text.replaceAll(kZhidieInternalAppName, kZhidieProductName);
}

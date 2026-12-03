// Kept free of imports so common.dart can use it without pulling in UI code.

const String kZhidieProductName = '知迭云电脑';
const String kZhidieInternalAppName = 'ZhidieDesk';

/// Host build (res/zhidie/brand-host.json): incoming only, installed on cloud PCs.
const String kZhidieHostProductName = '知迭云电脑被控端';
const String kZhidieHostInternalAppName = 'ZhidieHost';

/// Swaps the internal APP_NAME for the product name in user-visible text.
String zhidieBrandText(String text) {
  if (text.contains(kZhidieHostInternalAppName)) {
    text = text.replaceAll(kZhidieHostInternalAppName, kZhidieHostProductName);
  }
  if (text.contains(kZhidieInternalAppName)) {
    text = text.replaceAll(kZhidieInternalAppName, kZhidieProductName);
  }
  return text;
}

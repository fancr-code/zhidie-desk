import '../common.dart' show isMacOS, isWeb, isWindows;
import '../models/platform_model.dart' show bind;

bool get zhidieMacClient => isMacOS && !isWeb && !bind.isIncomingOnly();
bool get zhidieDesktopClient => isWindows || zhidieMacClient;

// desktop_drop 0.4.4 attaches every Mac drop view to mainFlutterWindow,
// even when its channel belongs to a remote subwindow.
bool get zhidieDropUploadSupported => isWindows;
bool get zhidieAgentSupported => isWindows;
bool get zhidieLanSupported => isWindows;
bool get zhidieMacLanUnavailable => zhidieMacClient && !zhidieLanSupported;
bool get zhidieAutoUpdateSupported => isWindows;
bool get zhidieBrandedTray => isWindows;

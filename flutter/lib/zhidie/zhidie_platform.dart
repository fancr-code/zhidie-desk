import '../common.dart' show isMacOS, isWeb, isWindows;
import '../models/platform_model.dart' show bind;

bool get zhidieMacClient => isMacOS && !isWeb && !bind.isIncomingOnly();
bool get zhidieDesktopClient => isWindows || zhidieMacClient;

// desktop_drop 0.4.4 attaches every Mac drop view to mainFlutterWindow,
// even when its channel belongs to a remote subwindow.
bool get zhidieDropUploadSupported => isWindows;
// Hidden on the Mac client for now; Windows (and Linux, as before) keep it.
bool get zhidieAgentSupported => !isMacOS;
bool get zhidieLanSupported => isWindows;
bool get zhidieMacLanUnavailable => zhidieMacClient && !zhidieLanSupported;
bool get zhidieAutoUpdateSupported => zhidieDesktopClient;
bool get zhidieBrandedTray => isWindows;

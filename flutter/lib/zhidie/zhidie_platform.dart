import 'package:flutter/foundation.dart' show TargetPlatform, defaultTargetPlatform;

import '../common.dart' show isMacOS, isWeb, isWindows;
import '../models/platform_model.dart' show bind;
import 'zhidie_addon_intro.dart' show ZhidieAddons;

bool get zhidieMacClient => isMacOS && !isWeb && !bind.isIncomingOnly();
bool get zhidieDesktopClient => isWindows || zhidieMacClient;

// desktop_drop 0.4.4 attaches every Mac drop view to mainFlutterWindow,
// even when its channel belongs to a remote subwindow.
bool get zhidieDropUploadSupported => isWindows;
bool get zhidieAgentOnMac => !isWeb && defaultTargetPlatform == TargetPlatform.macOS;
bool get zhidieAgentSupported => !zhidieAgentOnMac ||
    (ZhidieAddons.state.value.macAgentDesktop && !bind.isIncomingOnly() &&
        ZhidieAddons.hasCurrentRole);
bool get zhidieAgentEnabled => zhidieAgentSupported &&
    (!zhidieAgentOnMac || ZhidieAddons.state.value.agent);

bool get zhidieLanSupported => isWindows;
bool get zhidieMacLanUnavailable => zhidieMacClient && !zhidieLanSupported;
bool get zhidieAutoUpdateSupported => zhidieDesktopClient;
bool get zhidieBrandedTray => isWindows;

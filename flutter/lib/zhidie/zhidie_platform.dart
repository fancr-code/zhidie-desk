import 'package:flutter/foundation.dart' show TargetPlatform, defaultTargetPlatform;

import '../common.dart' show isMacOS, isWeb, isWindows;
import '../models/platform_model.dart' show bind;
import 'zhidie_addon_intro.dart' show ZhidieAddons;

bool get zhidieMacClient => isMacOS && !isWeb && !bind.isIncomingOnly();
bool get zhidieDesktopClient => isWindows || zhidieMacClient;

bool get zhidieDropUploadSupported => zhidieDesktopClient;
bool get zhidieAgentOnMac => !isWeb && defaultTargetPlatform == TargetPlatform.macOS;
bool get zhidieAgentSupported => !zhidieAgentOnMac ||
    (ZhidieAddons.state.value.macAgentDesktop && !bind.isIncomingOnly() &&
        ZhidieAddons.hasCurrentRole);
bool get zhidieAgentEnabled => zhidieAgentSupported &&
    (!zhidieAgentOnMac || ZhidieAddons.state.value.agent);

bool get zhidieLanSupported => zhidieDesktopClient;
bool get zhidieAutoUpdateSupported => zhidieDesktopClient;
bool get zhidieBrandedTray => isWindows;

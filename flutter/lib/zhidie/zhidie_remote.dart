import 'dart:convert';
import 'dart:ui' show Size;

import 'package:desktop_multi_window/desktop_multi_window.dart';
import 'package:flutter/foundation.dart';

import '../common.dart';
import '../consts.dart';
import '../main.dart';
import '../models/model.dart';
import '../models/platform_model.dart';
import '../models/state_model.dart';
import '../utils/multi_window_manager.dart';
import 'zhidie_platform.dart';

final Set<String> _autoFitTried = {};

/// Switches the remote display to the local monitor resolution once per
/// session and display, the same way the toolbar's "fit local" entry does,
/// so a maximized window shows no black bars.
void zhidieAutoFitResolution(FfiModel model, String peerId, bool isCache) {
  if (isCache || !isDesktop || isWeb) return;
  final ffi = model.parent.target;
  if (ffi == null || ffi.connType != ConnType.defaultConn) return;
  final display = model.pi.currentDisplay;
  if (display == kAllDisplayValue) return;
  if (!_autoFitTried.add('${model.sessionId}/$display')) return;
  // Give the first frame a moment, as a user click on the toolbar would.
  Future.delayed(const Duration(milliseconds: 800),
      () => _autoFit(model, ffi, peerId, display));
}

Future<void> _autoFit(
    FfiModel model, FFI ffi, String peerId, int display) async {
  try {
    if (ffi.closed || !model.keyboard) return;
    final pi = model.pi;
    if (pi.currentDisplay != display) return;
    if (stateGlobal.getLastResolutionGroupValue(peerId, display) != null) {
      return;
    }
    final d = pi.tryGetDisplayIfNotAllDisplay(display: display);
    if (d == null) return;
    final local = _localResolution();
    if (local == null || zhidieCapResolution(local) == null) return;
    Resolution? target;
    if (d.isVirtualDisplayResolution) {
      target = local;
    } else {
      for (final r in pi.resolutions) {
        if (r.width == local.width && r.height == local.height) {
          target = r;
          break;
        }
      }
    }
    if (target == null) return;
    final scale = d.scale;
    if ((d.width / scale).round() == target.width &&
        (d.height / scale).round() == target.height) {
      return;
    }
    await bind.sessionChangeResolution(
      sessionId: model.sessionId,
      display: display,
      width: target.width,
      height: target.height,
    );
  } catch (e) {
    debugPrint('zhidie auto fit resolution failed: $e');
  }
}

const _maxWidth = 1920;
const _maxHeight = 1080;

/// Cloud PCs stream at most 1920x1080; larger choices are not offered.
Resolution? zhidieCapResolution(Resolution r) =>
    r.width > _maxWidth || r.height > _maxHeight ? null : r;

List<Resolution> zhidieCapResolutions(List<Resolution> list) =>
    list.where((r) => zhidieCapResolution(r) != null).toList();

bool zhidieRejectResolution(int width, int height) {
  if (width <= _maxWidth && height <= _maxHeight) return false;
  showToast('云电脑最高支持 1920×1080');
  return true;
}

Resolution? zhidieLocalResolution() => _localResolution();

Resolution? _localResolution() {
  final mainDisplay = bind.mainGetMainDisplay();
  if (mainDisplay.isEmpty) return null;
  try {
    final display = json.decode(mainDisplay);
    final w = display['w'];
    final h = display['h'];
    if (w is int && h is int && w > 0 && h > 0) {
      return Resolution(w, h);
    }
  } catch (e) {
    debugPrint('Failed to decode $mainDisplay, $e');
  }
  return null;
}

/// A saved remote window frame can be a thin strip (saved across monitors);
/// it would come back whenever a maximized window is dragged, so a strip or a
/// tiny frame restores to the default size instead.
Size zhidieRemoteRestoreSize(Size saved) {
  final ratio = saved.width / saved.height;
  if (saved.width < 480 || saved.height < 360 || ratio > 4 || ratio < 0.25) {
    return const Size(1280, 720);
  }
  return saved;
}

/// New remote windows open maximized when no frame was saved yet; once the
/// user closes a window its frame is saved and upstream restores that instead.
void zhidieMaximizeNewRemoteWindow(
    String appType, Map<String, dynamic> argument) {
  if (!zhidieDesktopClient || appType != kAppTypeDesktopRemote) return;
  if (argument['screen_rect'] != null) return;
  final windowId = kWindowId;
  if (windowId == null) return;
  final key = windowFramePrefix + WindowType.RemoteDesktop.name;
  final peerId = argument['id'];
  if (peerId is String &&
      bind.mainGetPeerFlutterOptionSync(id: peerId, k: key).isNotEmpty) {
    return;
  }
  if (bind.getLocalFlutterOption(k: key).isNotEmpty) return;
  // Same delay as restoreWindowPosition uses before maximizing a sub window.
  Future.delayed(const Duration(milliseconds: 300), () async {
    try {
      await WindowController.fromWindowId(windowId).maximize();
    } catch (e) {
      debugPrint('zhidie maximize remote window failed: $e');
    }
  });
}

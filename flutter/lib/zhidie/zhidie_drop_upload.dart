import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:desktop_drop/desktop_drop.dart' show DropTarget;
import 'package:flutter/material.dart';
import 'package:flutter/services.dart' show MethodChannel;
import 'package:get/get.dart';

import '../common.dart' show OverlayKeyState, isMacOS, kMacOSPermChannel, readableFileSize;
import '../common/shared_state.dart' show CurrentDisplayState;
import '../consts.dart'
    show kMouseEventTypeDown, kPeerPlatformWindows, kPointerEventKindMouse;
import '../desktop/pages/remote_page.dart' show RemotePage;
import '../desktop/widgets/tabbar_widget.dart' show DesktopTabController;
import '../models/file_model.dart'
    show Entry, JobController, JobProgress, JobState, PathUtil;
import '../models/model.dart' show FFI;
import '../models/platform_model.dart';
import 'zhidie_platform.dart';
import 'zhidie_connection_diagnostics.dart';
import 'zhidie_elevated_drop.dart';
import 'zhidie_error.dart';
import 'zhidie_glass.dart';
import 'zhidie_remote_chrome.dart' show ZhidieRemoteChromeController;
import 'zhidie_theme.dart';

const _connectTimeout = Duration(seconds: 30);
const _idleDisconnect = Duration(seconds: 60);
const _autoHide = Duration(seconds: 6);
const _traceLimit = 256 * 1024;
const _targetTimeout = Duration(milliseconds: 1500);
const _onDesktop = '已传到对方桌面（松手处文件夹不可用）';
const _nameConflict = '遇到同名文件，已停止传输';

// AppKit reports logical points even on Retina. Windows reports physical pixels.
Offset zhidieUploadPoint(Offset position, double pixelRatio, {required bool macOS}) =>
    macOS ? position : position / pixelRatio;

String zhidieUploadDirectory(String root, String directory, String target,
    {required bool posixLocal, required bool windowsPeer}) {
  final local = posixLocal ? PathUtil.posixContext : PathUtil.windowsContext;
  var relative = local.relative(directory, from: root);
  if (relative == '.') return target;
  if (posixLocal && windowsPeer) relative = PathUtil.convert(relative, false, true);
  if (!posixLocal && !windowsPeer) relative = relative.replaceAll('\\', '/');
  return PathUtil.join(target, relative, windowsPeer);
}

String? zhidieUploadLoginError(Map<String, dynamic> event) {
  const denied = '没有文件传输连接许可，请重新连接';
  // Password and 2FA prompts still allow click approval. Account grant
  // requests also use a generic "Error" for both denial and network failure.
  if (event['type'] != 'error' || event['title'] != 'Login Error') return null;
  final text = event['text'];
  // A peer's Login Error may contain arbitrary text. Show only known reasons.
  return switch (text) {
    '无法连接授权平台，请检查网络后重试' || 'Offline' => null,
    'No permission of file transfer' => '对方未允许文件传输',
    '没有文件传输连接许可，请重新打开客服机位链接' ||
    '登录账号或平台已变更，请重新打开客服机位链接' ||
    '请先取得客户同意，再重新打开客服机位链接' ||
    '客户已关闭调试，请重新连接并输入调试密码' ||
    '设备与客服台机位不一致' ||
    '同一机位存在多个登记设备，暂停连接' ||
    '设备未就绪、租期已结束或当前账号没有连接权限' ||
    '连接授权过多，请稍后重试' ||
    '请先修改初始密码' ||
    '登录已失效，请重新登录' ||
    '平台未核验设备与机位的归属，已取消连接' => text as String,
    _ => denied,
  };
}

String zhidieUploadError(String error) {
  final text = error.toLowerCase();
  if (text.contains('no space left') || text.contains('disk full') ||
      text.contains('os error 112')) return '磁盘空间不足，请腾出空间后重试';
  if (text.contains('permission denied') || text.contains('access is denied') ||
      text.contains('os error 5)') || text == 'one-way-file-transfer-tip') {
    return '没有文件传输权限，请确认权限后重试';
  }
  if (text.contains('not found') || text.contains('no such file')) {
    return '找不到文件或文件夹，请确认路径后重试';
  }
  return zhidieError(error, fallback: '上传失败，请检查连接后重新拖放文件');
}

String zhidieUploadResult(String place, int done) =>
    done == 0 ? '已取消' : '$place · $done 项';

// Debug trail for drag-and-drop upload, beside the client's own log. Holds
// counts and steps only, never file names or paths.
void _trace(String line) {
  if (isMacOS) return;
  try {
    final appData = Platform.environment['APPDATA'];
    if (appData == null || appData.isEmpty) return;
    final dir = Directory('$appData\\${bind.mainGetAppNameSync()}\\log');
    dir.createSync(recursive: true);
    final file = File('${dir.path}\\zhidie-drop.log');
    final mode = file.existsSync() && file.lengthSync() > _traceLimit
        ? FileMode.write : FileMode.append;
    file.writeAsStringSync('${DateTime.now().toIso8601String()} $line\r\n',
        mode: mode, flush: true);
  } catch (_) {}
}

bool _elevatedTraceReady = false;

// The runner replays drops itself when the window runs elevated (see
// elevated_drop.cpp) and says so here first; this only traces it.
void _traceElevatedDrops() {
  if (_elevatedTraceReady) return;
  _elevatedTraceReady = true;
  const MethodChannel('zhidie/drop').setMethodCallHandler((call) async {
    if (call.method == 'elevated') {
      _trace('drop via WM_DROPFILES (elevated)');
    } else if (call.method == 'refused') {
      _trace('drop via WM_DROPFILES refused: not right after a mouse release');
    }
  });
}

enum _Step { waiting, sending, done, failed, cancelled }

class _Upload {
  final String path;
  final String name;
  final bool isDir;
  final int size;
  _Step step = _Step.waiting;
  int jobId = 0;
  String target = '';
  String error = '';
  // Remote folder picked by the peer: null while asking, empty for its Desktop.
  String? folder;
  String place = _onDesktop;
  JobProgress? job;
  _Upload(this.path, this.name, this.isDir, this.size);

  bool get active => step == _Step.waiting || step == _Step.sending;
}

/// Drag files from the local desktop onto the remote screen to upload them to
/// the remote folder under the drop point, else the remote user's Desktop.
/// Data goes over a separate, windowless
/// file-transfer session, never over the remote-control session itself.
class ZhidieDropUpload extends StatefulWidget {
  final ZhidieRemoteChromeController chrome;
  final Widget child;
  const ZhidieDropUpload({Key? key, required this.chrome, required this.child})
      : super(key: key);

  @override
  State<ZhidieDropUpload> createState() => _ZhidieDropUploadState();
}

class _ZhidieDropUploadState extends State<ZhidieDropUpload> {
  // Dialogs of the background session land in an offstage overlay: its
  // msgboxes would otherwise close the remote tab via closeConnection().
  final _muted = OverlayKeyState();
  final _uploads = <_Upload>[];
  FFI? _session;
  bool _ready = false;
  DateTime? _startedAt;
  DateTime? _readyAt;
  Worker? _displayGuard;
  Timer? _tick;
  Timer? _idle;
  Timer? _hide;
  bool _hovering = false;
  bool _panel = false;
  String _notice = '';

  FFI? get _remote => widget.chrome.ffi;

  bool get _enabled => zhidieDropUploadSupported && !bind.isIncomingOnly();

  @override
  void initState() {
    super.initState();
    if (!_enabled) return;
    if (isMacOS) {
      unawaited(_enableMacDrop());
    } else {
      _traceElevatedDrops();
    }
  }

  Future<void> _enableMacDrop() async {
    try {
      if (await kMacOSPermChannel.invokeMethod<bool>('enableRemoteFileDrop') == true) return;
    } catch (_) {
      // Older runners do not have a window-scoped drop target.
    }
    if (mounted) _showNotice('当前窗口无法拖放上传，请点击「文件传输」。');
  }

  bool get _selected {
    if (!Get.isRegistered<DesktopTabController>()) return true;
    final tabs = Get.find<DesktopTabController>().state.value;
    if (tabs.tabs.isEmpty) return false;
    final page = tabs.selectedTabInfo.page;
    return page is! RemotePage || page.zhidieChrome == widget.chrome;
  }

  @override
  void dispose() {
    _hide?.cancel();
    _closeSession(disposing: true);
    super.dispose();
  }

  void _setHover(bool hovering) {
    final show = hovering && _selected && widget.chrome.ready;
    if (show != _hovering && mounted) setState(() => _hovering = show);
  }

  void _onDrop(List<String> paths, Offset position, {bool confirmed = false}) {
    _setHover(false);
    final remote = _remote;
    _trace('drop: ${paths.length} item(s), remote=${remote != null}, '
        'selected=$_selected, ready=${widget.chrome.ready}, '
        'file=${remote?.ffiModel.permissions['file']}, session=${_session != null}');
    if (paths.isEmpty || remote == null || !_selected || !widget.chrome.ready) {
      return;
    }
    if (remote.ffiModel.permissions['file'] == false) {
      _showNotice('对方未允许文件传输');
      return;
    }
    if (!confirmed && zhidieProcessElevated()) {
      final full = zhidieAbsolutePaths(paths);
      if (full.length != paths.length) {
        _trace('elevated drop: ${paths.length - full.length} non-absolute path(s) dropped');
      }
      if (full.isNotEmpty) unawaited(_confirmElevatedDrop(remote, full, position));
      return;
    }
    final added = <_Upload>[];
    for (final path in paths) {
      final type = FileSystemEntity.typeSync(path);
      if (type == FileSystemEntityType.notFound) continue;
      final isDir = type == FileSystemEntityType.directory;
      var size = 0;
      if (!isDir) {
        try {
          size = File(path).lengthSync();
        } catch (_) {}
      }
      final local = isMacOS ? PathUtil.posixContext : PathUtil.windowsContext;
      added.add(_Upload(path, local.basename(path), isDir, size));
    }
    _uploads.addAll(added);
    if (!_uploads.any((e) => e.active)) return;
    unawaited(_resolveFolder(remote, position, added));
    _idle?.cancel();
    _idle = null;
    _hide?.cancel();
    _hide = null;
    setState(() {
      _notice = '';
      _panel = true;
    });
    if (_session == null) {
      _connect(remote);
    } else if (_ready) {
      unawaited(_sendWaiting());
    }
  }

  // The peer picks the folder under the drop point; an older peer never
  // answers, so its files go to the Desktop as before.
  Future<void> _resolveFolder(
      FFI remote, Offset position, List<_Upload> uploads) async {
    var folder = '';
    var place = _onDesktop;
    var how = 'fallback:outside screen';
    final logical = zhidieUploadPoint(position, MediaQuery.of(context).devicePixelRatio,
        macOS: isMacOS);
    final point = remote.inputModel.handlePointerDevicePos(
        kPointerEventKindMouse,
        logical.dx,
        logical.dy,
        false,
        kMouseEventTypeDown);
    if (point != null) {
      how = 'fallback:no reply';
      final id = bind.sessionZhidieDropTarget(
          sessionId: remote.sessionId,
          display: remote.ffiModel.pi.currentDisplay,
          x: point.x.toInt(),
          y: point.y.toInt());
      final deadline = DateTime.now().add(_targetTimeout);
      while (id != 0 && DateTime.now().isBefore(deadline)) {
        await Future.delayed(const Duration(milliseconds: 100));
        final reply = bind.sessionZhidieDropFolder(id: id);
        if (reply.isEmpty) continue;
        try {
          final json = jsonDecode(reply);
          final kind = json['kind'];
          final path = json['path'];
          if (kind == 'folder' && path is String && path.isNotEmpty) {
            folder = path;
            final label = json['label'];
            place = '已传到 ${label is String && label.isNotEmpty ? label : PathUtil.windowsContext.basename(path)}';
            how = 'folder';
          } else if (kind == 'desktop') {
            how = 'desktop';
          } else {
            place = '已放到桌面（该位置不能放文件）';
            how = 'fallback:peer';
          }
        } catch (_) {
          how = 'fallback:bad reply';
        }
        break;
      }
    }
    _trace('target: $how');
    for (final upload in uploads) {
      upload.folder = folder;
      upload.place = place;
    }
    if (!mounted) return;
    setState(() {});
    if (_ready) unawaited(_sendWaiting());
  }

  void _showNotice(String text) {
    _hide?.cancel();
    setState(() {
      _notice = text;
      _panel = true;
    });
    _hide = Timer(const Duration(seconds: 4), () {
      _hide = null;
      if (!mounted) return;
      setState(() {
        _notice = '';
        _panel = _uploads.any((e) => e.active);
      });
    });
  }

  void _connect(FFI remote) {
    _trace('file-transfer session: start');
    final session = FFI(null);
    _session = session;
    _ready = false;
    _readyAt = null;
    _startedAt = DateTime.now();
    session.dialogManager.setOverlayState(_muted);
    session.ffiModel.onBackgroundMsgBox = (event) {
      if (!mounted || !identical(_session, session) || _ready) return false;
      final reason = zhidieUploadLoginError(event);
      if (reason == null) return false;
      _trace('file-transfer session: login rejected');
      _notice = reason;
      _failActive(reason);
      _closeSession();
      return true;
    };
    _guardDisplay(remote, session);
    session.start(remote.id,
        isFileTransfer: true,
        connToken: bind.sessionGetConnToken(sessionId: remote.sessionId),
        loginMethod: bind.sessionGetCommonSync(
                sessionId: remote.sessionId, key: 'login_method', param: '') ??
            '');
    final diagnostic = ZhidieConnectionDiagnostic.start(file: true);
    _tick = Timer.periodic(const Duration(milliseconds: 400), (_) => _onTick(diagnostic));
  }

  // Upstream peer-info handling writes this peer's shared "current display"
  // state, which in this window drives which display the remote page renders.
  void _guardDisplay(FFI remote, FFI session) {
    try {
      final display = CurrentDisplayState.find(remote.id);
      _displayGuard = ever<int>(display, (value) {
        final current = remote.ffiModel.pi.currentDisplay;
        if (value != current && value == session.ffiModel.pi.currentDisplay) {
          display.value = current;
        }
      });
    } catch (_) {}
  }

  void _onTick(ZhidieConnectionDiagnostic? diagnostic) {
    final session = _session;
    if (session == null || !mounted) return;
    final now = DateTime.now();
    if (!_ready) {
      final home = session.fileModel.remoteController.options.value.home;
      if (session.ffiModel.pi.isSet.isTrue && home.isNotEmpty) {
        _ready = true;
        _readyAt = now;
        _trace('file-transfer session: ready');
        unawaited(_sendWaiting());
      } else if (now.difference(_startedAt ?? now) > _connectTimeout) {
        diagnostic?.transferTimedOut();
        _trace('file-transfer session: timeout, peer info=${session.ffiModel.pi.isSet.isTrue}');
        _failActive('无法建立文件传输连接，请检查网络后重试');
        _closeSession();
        return;
      }
    } else if (_displayGuard != null &&
        now.difference(_readyAt ?? now) > const Duration(seconds: 2)) {
      _displayGuard?.dispose();
      _displayGuard = null;
    }
    if (_idle != null) return;
    for (final upload in _uploads) {
      final job = upload.job;
      if (upload.step != _Step.sending || job == null) continue;
      if (job.err == 'skipped' ||
          (job.state == JobState.done && job.err == 'cancel')) {
        upload.step = _Step.failed;
        upload.error = _nameConflict;
      } else if (job.state == JobState.done) {
        upload.step = _Step.done;
      } else if (job.state == JobState.error) {
        upload.step = job.err == 'cancel' ? _Step.cancelled : _Step.failed;
        upload.error = job.err == 'cancel' ? '' : zhidieUploadError(job.err);
      }
    }
    setState(() {});
    _afterChange();
  }

  Future<void> _sendWaiting() async {
    final session = _session;
    if (session == null || !_ready) return;
    final batch = _uploads
        .where((e) => e.step == _Step.waiting && e.folder != null)
        .toList();
    if (batch.isEmpty) return;
    for (final upload in batch) {
      upload.step = _Step.sending;
    }
    final windows = session.ffiModel.pi.platform == kPeerPlatformWindows;
    final home = session.fileModel.remoteController.options.value.home;
    final desktop = PathUtil.join(home, 'Desktop', windows);
    final listed = <String, Set<String>>{};
    for (final upload in batch) {
      final dir = upload.folder!.isEmpty ? desktop : upload.folder!;
      listed[dir] ??= await _remoteNames(session, dir, windows);
    }
    if (!identical(session, _session)) return;
    final jobs = session.fileModel.jobController;
    final ids = <int>[];
    for (final upload in batch) {
      if (upload.step != _Step.sending) continue;
      final dir = upload.folder!.isEmpty ? desktop : upload.folder!;
      final taken = listed[dir]!;
      final name = _freeName(upload.name, upload.isDir, taken, windows);
      taken.add(windows ? name.toLowerCase() : name);
      upload.target = PathUtil.join(dir, name, windows);
      upload.jobId = jobs.addTransferJob(
          Entry()
            ..path = upload.path
            ..name = name
            ..size = upload.size,
          false);
      final index = jobs.getJob(upload.jobId);
      upload.job = index < 0 ? null : jobs.jobTable[index];
      ids.add(upload.jobId);
    }
    if (ids.isEmpty) return;
    // Overlapping drops share a cancel-on-conflict batch so partial directories
    // cannot be reported as complete.
    jobs.registerTransferConflictBatch(ids, batchId: 1);
    jobs.rememberTransferConflictBatch(ids.first, false);
    for (final upload in batch) {
      if (upload.jobId == 0 || upload.step != _Step.sending) continue;
      unawaited(bind.sessionSendFiles(
          sessionId: session.sessionId,
          actId: upload.jobId,
          path: upload.path,
          to: upload.target,
          fileNum: 0,
          includeHidden: true,
          isRemote: false,
          isDir: upload.isDir));
      if (upload.isDir) unawaited(_createEmptyDirs(session, upload, windows));
    }
    if (mounted) setState(() {});
  }

  Future<Set<String>> _remoteNames(FFI session, String dir, bool windows) async {
    try {
      final listing = await session.fileModel.fileFetcher
          .fetchDirectory(dir, false, true)
          .timeout(const Duration(seconds: 8));
      return listing.entries
          .map((e) => windows ? e.name.toLowerCase() : e.name)
          .toSet();
    } catch (_) {
      return <String>{};
    }
  }

  Future<void> _createEmptyDirs(FFI session, _Upload upload, bool windows) async {
    try {
      final dirs = await session.fileModel.fileFetcher
          .readEmptyDirs(upload.path, true, true);
      for (final dir in dirs) {
        final target = zhidieUploadDirectory(upload.path, dir.path, upload.target,
            posixLocal: isMacOS, windowsPeer: windows);
        await bind.sessionCreateDir(
            sessionId: session.sessionId,
            actId: JobController.jobID.next(),
            path: target,
            isRemote: true);
      }
    } catch (_) {}
  }

  void _cancel(_Upload upload) {
    final session = _session;
    if (upload.step == _Step.sending && session != null && upload.jobId != 0) {
      unawaited(session.fileModel.jobController.cancelJob(upload.jobId));
    }
    setState(() => upload.step = _Step.cancelled);
    _afterChange();
  }

  void _failActive(String error) {
    for (final upload in _uploads.where((e) => e.active)) {
      upload.step = _Step.failed;
      upload.error = error;
    }
    if (mounted) setState(() {});
  }

  void _afterChange() {
    if (_uploads.any((e) => e.active)) return;
    if (_session != null && _idle == null) {
      _idle = Timer(_idleDisconnect, _closeSession);
    }
    if (_panel && _hide == null && _notice.isEmpty &&
        !_uploads.any((e) => e.step == _Step.failed)) {
      _hide = Timer(_autoHide, () {
        if (mounted) setState(_clearPanel);
      });
    }
  }

  void _clearPanel() {
    _hide?.cancel();
    _hide = null;
    _panel = false;
    _notice = '';
    _uploads.removeWhere((e) => !e.active);
  }

  void _closeSession({bool disposing = false}) {
    _tick?.cancel();
    _tick = null;
    _idle?.cancel();
    _idle = null;
    _displayGuard?.dispose();
    _displayGuard = null;
    final session = _session;
    _session = null;
    _ready = false;
    if (session == null) return;
    if (!disposing && _uploads.any((e) => e.active)) _failActive('连接已断开，请重新连接后上传');
    unawaited(session.fileModel.evtLoop.close());
    unawaited(session.close());
  }

  Future<void> _confirmElevatedDrop(
      FFI remote, List<String> paths, Offset position) async {
    final ok = await zhidieConfirmElevatedDrop(context, paths: paths,
        peerId: remote.id, peerName: remote.ffiModel.pi.hostname);
    _trace('elevated drop: ${ok ? 'confirmed' : 'cancelled'}');
    if (ok && mounted) _onDrop(paths, position, confirmed: true);
  }

  @override
  Widget build(BuildContext context) {
    if (!_enabled) return widget.child;
    return DropTarget(
      onDragEntered: (_) {
        _trace('drag entered');
        _setHover(true);
      },
      onDragExited: (_) => _setHover(false),
      onDragDone: (detail) => _onDrop(
          detail.files.map((f) => f.path).toList(), detail.globalPosition),
      child: Stack(fit: StackFit.expand, children: [
        widget.child,
        Offstage(child: Overlay(key: _muted.key)),
        if (_hovering)
          Positioned.fill(child: IgnorePointer(
              child: _DropVeil(host: _remote?.ffiModel.pi.hostname ?? ''))),
        if (_panel && (_notice.isNotEmpty || _uploads.isNotEmpty))
          Positioned(right: 16, bottom: 16, child: _buildPanel(context)),
      ]),
    );
  }

  Widget _buildPanel(BuildContext context) {
    final sending = _uploads.where((e) => e.active).length;
    final failed = _uploads.where((e) => e.step == _Step.failed).length;
    final done = _uploads.where((e) => e.step == _Step.done).length;
    final summary = _notice.isNotEmpty
        ? _notice
        : sending > 0
            ? (_ready ? '正在传输 $sending 项' : '正在建立文件传输连接…')
            : failed > 0
                ? '$failed 项未完成'
                : zhidieUploadResult(_donePlace(), done);
    return Listener(
      behavior: HitTestBehavior.opaque,
      child: SizedBox(width: 320, child: ZhidieFrost(radius: 16,
        child: Padding(
          padding: const EdgeInsets.fromLTRB(14, 10, 6, 10),
          child: Column(mainAxisSize: MainAxisSize.min, children: [
            Row(children: [
              Icon(_notice.isNotEmpty ? Icons.info_outline_rounded
                  : Icons.drive_folder_upload_rounded,
                  size: 18, color: ZhidieColors.accent(context)),
              const SizedBox(width: 8),
              Expanded(child: Text(summary, style: const TextStyle(
                  fontSize: 13, fontWeight: FontWeight.w600))),
              if (sending == 0)
                IconButton(
                  tooltip: '关闭',
                  splashRadius: 16,
                  iconSize: 16,
                  icon: Icon(Icons.close_rounded,
                      color: ZhidieColors.subText(context)),
                  onPressed: () => setState(_clearPanel),
                ),
            ]),
            if (_notice.isEmpty && _uploads.isNotEmpty) ...[
              const SizedBox(height: 4),
              ConstrainedBox(
                constraints: const BoxConstraints(maxHeight: 248),
                child: ListView.builder(shrinkWrap: true, padding: EdgeInsets.zero,
                  itemCount: _uploads.length,
                  itemBuilder: (context, index) =>
                      _row(context, _uploads[_uploads.length - 1 - index])),
              ),
            ],
          ]),
        ),
      )),
    );
  }

  String _donePlace() {
    final places =
        _uploads.where((e) => e.step == _Step.done).map((e) => e.place).toSet();
    return places.length == 1 ? places.first : '已传到对方电脑';
  }

  Widget _row(BuildContext context, _Upload upload) {
    final dark = ZhidieColors.isDark(context);
    final job = upload.job;
    final total = job?.totalSize ?? upload.size;
    final progress = upload.step == _Step.done ? 1.0
        : job != null && total > 0 ? job.percent.clamp(0.0, 1.0).toDouble() : null;
    final String status;
    Color statusColor = ZhidieColors.subText(context);
    switch (upload.step) {
      case _Step.waiting:
        status = _ready ? '排队中' : '等待连接…';
        break;
      case _Step.sending:
        status = job == null || total <= 0 ? '准备中…'
            : '${job.percentText}'
              '${job.speed > 0 ? ' · ${readableFileSize(job.speed)}/s' : ''}';
        break;
      case _Step.done:
        status = '已完成';
        statusColor = dark ? ZhidieColors.darkSuccess : ZhidieColors.onlineText;
        break;
      case _Step.failed:
        status = upload.error == _nameConflict ? upload.error : '失败';
        statusColor = ZhidieColors.destructive(context);
        break;
      case _Step.cancelled:
        status = '已取消';
        break;
    }
    return Padding(
      padding: const EdgeInsets.only(top: 6, right: 8),
      child: Row(children: [
        Icon(upload.isDir ? Icons.folder_rounded : Icons.insert_drive_file_rounded,
            size: 18, color: (dark ? ZhidieColors.darkAccent : ZhidieColors.deepTeal).withOpacity(.75)),
        const SizedBox(width: 8),
        Expanded(child: Column(
            crossAxisAlignment: CrossAxisAlignment.start, children: [
          Row(children: [
            Expanded(child: Text(upload.name, maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: const TextStyle(fontSize: 12.5))),
            const SizedBox(width: 8),
            Tooltip(
              message: upload.error,
              child: Text(status,
                  style: TextStyle(fontSize: 11.5, color: statusColor)),
            ),
          ]),
          if (upload.active) ...[
            const SizedBox(height: 5),
            ClipRRect(
              borderRadius: BorderRadius.circular(2),
              child: LinearProgressIndicator(
                value: progress,
                minHeight: 3,
                backgroundColor: dark ? ZhidieColors.darkBorder : ZhidieColors.tealMist.withOpacity(.6),
                valueColor: AlwaysStoppedAnimation(ZhidieColors.accent(context)),
              ),
            ),
          ],
        ])),
        if (upload.active)
          IconButton(
            tooltip: '取消',
            splashRadius: 14,
            iconSize: 15,
            padding: EdgeInsets.zero,
            constraints: const BoxConstraints(minWidth: 26, minHeight: 26),
            icon: Icon(Icons.close_rounded, color: ZhidieColors.subText(context)),
            onPressed: () => _cancel(upload),
          )
        else
          const SizedBox(width: 26),
      ]),
    );
  }
}

String _freeName(String name, bool isDir, Set<String> taken, bool windows) {
  String key(String value) => windows ? value.toLowerCase() : value;
  if (!taken.contains(key(name))) return name;
  final dot = isDir ? -1 : name.lastIndexOf('.');
  final stem = dot > 0 ? name.substring(0, dot) : name;
  final ext = dot > 0 ? name.substring(dot) : '';
  for (var i = 2;; i++) {
    final candidate = '$stem ($i)$ext';
    if (!taken.contains(key(candidate))) return candidate;
  }
}

class _DropVeil extends StatelessWidget {
  final String host;
  const _DropVeil({required this.host});

  @override
  Widget build(BuildContext context) => Container(
    margin: const EdgeInsets.all(10),
    decoration: BoxDecoration(
      color: ZhidieColors.isDark(context)
          ? ZhidieColors.darkBackground.withOpacity(.48) : ZhidieColors.tealMist.withOpacity(.28),
      borderRadius: BorderRadius.circular(18),
      border: Border.all(color: (ZhidieColors.isDark(context)
          ? ZhidieColors.darkAccent : ZhidieColors.tealLight).withOpacity(.9), width: 2),
    ),
    child: Center(child: SizedBox(width: 300, child: ZhidieFrost(radius: 22,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 24, vertical: 22),
        child: Column(mainAxisSize: MainAxisSize.min, children: [
          Container(
            width: 52, height: 52,
            decoration: BoxDecoration(
                shape: BoxShape.circle, gradient: ZhidieColors.gradient(context)),
            child: const Icon(Icons.file_upload_outlined,
                color: Colors.white, size: 26),
          ),
          const SizedBox(height: 14),
          const Text('松开即可传到对方电脑',
              style: TextStyle(fontSize: 15, fontWeight: FontWeight.w600)),
          const SizedBox(height: 6),
          Text('${host.isEmpty ? '' : '$host：'}放到松手处的文件夹，不能放时放桌面',
              textAlign: TextAlign.center,
              style: TextStyle(fontSize: 12.5,
                  color: ZhidieColors.subText(context))),
        ]),
      ),
    ))),
  );
}

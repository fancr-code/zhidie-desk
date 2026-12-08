import 'dart:async';
import 'dart:convert';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/material.dart';
import 'package:window_manager/window_manager.dart';

import '../common.dart' show globalKey;
import '../models/platform_model.dart';
import 'zhidie_dialog_style.dart';
import 'zhidie_glass.dart';
import 'zhidie_privacy.dart'
    show zhidieBridgeTokenFor, zhidieConfirm, zhidieConfirmTokenRevoke, zhidieShortTime;
import 'zhidie_theme.dart';

const _mono = TextStyle(fontFamily: 'Consolas', fontSize: 12.5, height: 1.5);
const _projectTip = '在 T3 里选项目「本机（经知迭）」，新开会话后生效';
const _decisionTimeout = 120;

const kZhidieBridgeDataNote = '通过本机桥读到的文件内容会显示在 T3 里，并发送给智能体所用的'
    '大模型服务商（如 Anthropic、OpenAI）；只授权需要的文件夹';

/// Starts the token monitor (expiry, cloud PC cleanup retries) even if the
/// panel is never opened.
void zhidieStartBridgeTokenMonitor() => bind.mainZhidieBridgeTokens();

class ZhidieBridgeStatus {
  final bool on, ready, write;
  final String peerId, offReason;
  final List<String> folders;
  final int? remainingSecs;
  final List<ZhidieBackgroundTask> backgroundTasks;

  const ZhidieBridgeStatus({this.on = false, this.ready = false,
      this.write = false, this.peerId = '', this.offReason = '',
      this.folders = const [], this.remainingSecs, this.backgroundTasks = const []});

  factory ZhidieBridgeStatus.fromJson(Map<String, dynamic> json) {
    final folders = json['folders'];
    final remaining = json['remaining_secs'];
    final tasks = json['background_tasks'];
    return ZhidieBridgeStatus(
      on: json['on'] == true,
      ready: json['ready'] == true,
      write: json['write'] == true,
      peerId: '${json['peer_id'] ?? ''}',
      offReason: json['off_reason'] is String ? json['off_reason'] : '',
      folders: folders is List ? folders.map((e) => '$e').toList() : const [],
      remainingSecs: remaining is num ? remaining.toInt() : null,
      backgroundTasks: [
        if (tasks is List)
          for (final task in tasks)
            if (task is Map<String, dynamic>) ZhidieBackgroundTask.fromJson(task),
      ],
    );
  }

  bool get hasRunningBackgroundTasks => backgroundTasks.any((task) => task.running);

  String get remainingText {
    final secs = remainingSecs;
    if (secs == null) return '直到断开云电脑';
    final minutes = (secs / 60).ceil();
    return minutes >= 60
        ? '剩余 ${minutes ~/ 60} 小时 ${minutes % 60} 分钟'
        : '剩余 $minutes 分钟';
  }
}

class ZhidieBackgroundTask {
  final String id, name, command, status;
  final int elapsedSecs;

  ZhidieBackgroundTask.fromJson(Map<String, dynamic> json)
      : id = json['id'] as String,
        name = json['name'] as String,
        command = json['command'] as String,
        status = json['status'] as String,
        elapsedSecs = (json['elapsed_secs'] as num).toInt();

  bool get running => status == 'running';

  String get statusText => switch (status) {
    'running' => '运行中',
    'finished' => '已结束',
    'stopped' => '已停止',
    'timed_out' => '超时',
    _ => status,
  };

  String get elapsedText => [
    if (elapsedSecs >= 3600) '${elapsedSecs ~/ 3600} 小时',
    if (elapsedSecs >= 60) '${elapsedSecs ~/ 60 % 60} 分钟',
    '${elapsedSecs % 60} 秒',
  ].join(' ');
}

class ZhidieBridgeRequest {
  final int id;
  final String tool, detail;
  final int sinceMs;
  final bool installs, elevates;
  const ZhidieBridgeRequest(this.id, this.tool, this.detail, this.sinceMs,
      {this.installs = false, this.elevates = false});
}

class ZhidieBridgeGrant {
  final List<String> folders;
  final bool write;
  final int minutes;
  final String tokenTtl; // 1h / 1d / 7d / 30d
  const ZhidieBridgeGrant(this.folders, this.write, this.minutes,
      [this.tokenTtl = '1d']);

  String toJson() => jsonEncode({'folders': folders, 'write': write,
      'minutes': minutes, 'token_ttl': tokenTtl});
}

/// Polls the local bridge while it is on and raises the per-call approval
/// window from wherever the main window is. Lives for the whole process: the
/// bridge closes with it.
class ZhidieBridge extends ChangeNotifier {
  static final instance = ZhidieBridge._();
  ZhidieBridge._();

  var status = const ZhidieBridgeStatus();
  String _dismissedReason = '';
  Timer? _poll;
  ZhidieBridgeRequest? _asking;
  final _answered = <int>{};

  String get offReason =>
      !status.on && status.offReason != _dismissedReason ? status.offReason : '';

  void dismissOffReason() {
    _dismissedReason = status.offReason;
    notifyListeners();
  }

  bool activeFor(String id) => status.on && status.peerId == id;

  /// Returns '' once the bridge is listening, otherwise the reason.
  String start(String id, ZhidieBridgeGrant grant) {
    final error = bind.mainZhidieBridgeStart(id: id, grant: grant.toJson());
    if (error.isEmpty) _watch();
    return error;
  }

  void stop(String id) {
    bind.mainZhidieBridgeStop(id: id);
    _read();
  }

  String stopBackground(String id) {
    final error = bind.mainZhidieBridgeStopBackground(id: id);
    _read();
    return error;
  }

  void _watch() {
    _poll ??= Timer.periodic(const Duration(seconds: 1), (_) => _read());
    _read();
  }

  void _read() {
    try {
      final json = jsonDecode(bind.mainZhidieBridgeStatus());
      if (json is Map<String, dynamic>) status = ZhidieBridgeStatus.fromJson(json);
    } catch (_) {}
    if (!status.on) {
      if (!status.hasRunningBackgroundTasks) {
        _poll?.cancel();
        _poll = null;
      }
      _answered.clear();
    }
    _askPending(status.on && status.write ? _pending() : const []);
    notifyListeners();
  }

  List<ZhidieBridgeRequest> _pending() {
    try {
      final json = jsonDecode(bind.mainZhidieBridgePending());
      if (json is List) {
        return [
          for (final item in json)
            if (item is Map && item['id'] is num)
              ZhidieBridgeRequest((item['id'] as num).toInt(),
                  '${item['tool'] ?? ''}', '${item['detail'] ?? ''}',
                  item['since_ms'] is num ? (item['since_ms'] as num).toInt() : 0,
                  installs: item['installs'] == true, elevates: item['elevates'] == true),
        ];
      }
    } catch (_) {}
    return const [];
  }

  void _askPending(List<ZhidieBridgeRequest> pending) {
    final asking = _asking;
    if (asking != null) {
      // The server answers "deny" after its timeout; the item then drops out.
      if (!pending.any((r) => r.id == asking.id)) {
        _asking = null;
        final context = globalKey.currentContext;
        if (context != null) Navigator.of(context).popUntil((r) => r is! _ApprovalRoute);
      }
      return;
    }
    final next = pending.where((r) => !_answered.contains(r.id)).firstOrNull;
    final context = globalKey.currentContext;
    if (next == null || context == null) return;
    _asking = next;
    _bringToFront();
    Navigator.of(context).push(_ApprovalRoute(next)).then((decision) {
      _answered.add(next.id);
      if (_asking?.id == next.id) _asking = null;
      if (decision != null) bind.mainZhidieBridgeDecide(id: next.id, decision: decision);
    });
  }

  Future<void> _bringToFront() async {
    try {
      if (await windowManager.isMinimized()) await windowManager.restore();
      await windowManager.show();
      await windowManager.focus();
    } catch (_) {}
  }
}

class _ApprovalRoute extends DialogRoute<String> {
  _ApprovalRoute(ZhidieBridgeRequest request) : super(
      context: globalKey.currentContext!,
      barrierDismissible: false,
      barrierColor: zhidieDialogBarrierColor(Colors.black54),
      builder: (context) => ZhidieBridgeApprovalDialog(request: request));
}

/// One write or command call from the cloud PC's agent, waiting for the user.
class ZhidieBridgeApprovalDialog extends StatefulWidget {
  final ZhidieBridgeRequest request;
  final DateTime Function() now;
  const ZhidieBridgeApprovalDialog(
      {Key? key, required this.request, this.now = DateTime.now})
      : super(key: key);

  @override
  State<ZhidieBridgeApprovalDialog> createState() => _ApprovalState();
}

class _ApprovalState extends State<ZhidieBridgeApprovalDialog> {
  Timer? _tick;

  @override
  void initState() {
    super.initState();
    _tick = Timer.periodic(const Duration(seconds: 1), (_) {
      if (mounted) setState(() {});
    });
  }

  @override
  void dispose() {
    _tick?.cancel();
    super.dispose();
  }

  int get _left {
    final since = widget.request.sinceMs;
    if (since <= 0) return _decisionTimeout;
    final elapsed = widget.now().millisecondsSinceEpoch - since;
    return (_decisionTimeout - elapsed ~/ 1000).clamp(0, _decisionTimeout);
  }

  @override
  Widget build(BuildContext context) {
    final r = widget.request;
    final background = r.tool == 'start_background';
    final sub = ZhidieColors.subText(context);
    void answer(String decision) => Navigator.of(context).pop(decision);
    return zhidieDialogBlur(AlertDialog(
      scrollable: background,
      title: const Row(children: [
        ZhidieDialogIcon(icon: Icons.shield_outlined, color: ZhidieColors.orange),
        SizedBox(width: 12),
        Flexible(child: Text('云电脑智能体请求操作本机')),
      ]),
      content: SizedBox(width: 520, child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(children: [
            Text('操作', style: TextStyle(fontSize: 13, color: sub)),
            const SizedBox(width: 10),
            Text(_toolName(r.tool), style: TextStyle(fontSize: 14,
                fontWeight: FontWeight.w600, color: ZhidieColors.text(context))),
            const Spacer(),
            Text('$_left 秒后自动拒绝', style: TextStyle(fontSize: 12, color: sub)),
          ]),
          const SizedBox(height: 10),
          Container(
            constraints: const BoxConstraints(maxHeight: 220),
            width: double.infinity,
            padding: const EdgeInsets.all(12),
            decoration: BoxDecoration(
              color: ZhidieColors.text(context).withOpacity(.05),
              borderRadius: BorderRadius.circular(10),
              border: Border.all(color: ZhidieColors.text(context).withOpacity(.08)),
            ),
            child: SingleChildScrollView(
                child: SelectableText(r.detail,
                    style: _mono.copyWith(color: ZhidieColors.text(context)))),
          ),
          const SizedBox(height: 10),
          if (background) ...[
            const Text('这条命令会在后台一直运行，不受 10 分钟限制，'
                '直到它自己结束、被停止，或最长 24 小时',
                style: TextStyle(color: ZhidieColors.orange, fontWeight: FontWeight.w700)),
            const SizedBox(height: 10),
          ],
          if (r.installs || r.elevates) ...[
            Text(zhidieBridgeRiskNote(r),
                style: const TextStyle(color: ZhidieColors.orange, fontWeight: FontWeight.w700)),
            const SizedBox(height: 10),
          ],
          Text('请确认是你刚才让智能体做的；不确定就点「拒绝」。',
              style: TextStyle(fontSize: 12.5, color: sub)),
        ],
      )),
      // Installing or asking for admin: refusing is the prominent button.
      actions: r.installs || r.elevates ? [
        FilledButton(onPressed: () => answer('deny'), child: const Text('拒绝')),
        if (!background && !r.elevates)
          OutlinedButton(onPressed: () => answer('allow_10m'),
              child: const Text('这 10 分钟内同类都允许')),
        OutlinedButton(onPressed: () => answer('allow'), child: const Text('允许')),
      ] : [
        OutlinedButton(onPressed: () => answer('deny'), child: const Text('拒绝')),
        if (!background)
          OutlinedButton(onPressed: () => answer('allow_10m'),
              child: const Text('这 10 分钟内同类都允许')),
        FilledButton(onPressed: () => answer('allow'), child: const Text('允许')),
      ],
    ));
  }
}

String zhidieBridgeRiskNote(ZhidieBridgeRequest r) => [
      if (r.installs) '会在你的电脑上安装软件。',
      if (r.elevates) '需要管理员权限：点「允许」后，Windows 一般还会弹出管理员确认，点「是」才会继续。',
    ].join('\n');

String _toolName(String tool) => const {
      'write_file': '写入文件',
      'edit_file': '修改文件',
      'make_dir': '新建文件夹',
      'move_path': '移动或重命名',
      'delete_path': '删除（进回收站）',
      'run_command': '运行命令',
      'start_background': '启动后台任务',
      'background_status': '查看后台任务',
      'stop_background': '请求停止后台任务',
      'background_finished': '后台任务已结束',
      'background_stopped': '后台任务已停止',
      'background_timed_out': '后台任务超时',
      'read_file': '读取文件',
      'list_dir': '列出文件夹',
      'search_files': '搜索文件',
      'local_info': '查看本机信息',
    }[tool] ?? tool;

/// Asks which folders, what access and for how long. Nothing is preselected
/// except the duration: the user picks folders and access themselves.
class ZhidieBridgeAuthorizeDialog extends StatefulWidget {
  final String deviceName;
  final List<String> initialFolders;
  final bool? initialWrite;
  final Future<String?> Function() pickFolder;
  final String Function(String path) checkFolder;
  /// Set when this cloud PC already holds a valid token: the bridge reuses it,
  /// so the validity choice would not apply.
  final DateTime? tokenExpires;
  /// Asks, then revokes that token; returns '' or the error, null if cancelled.
  final Future<String?> Function()? onRevokeToken;

  const ZhidieBridgeAuthorizeDialog({Key? key, required this.deviceName,
      this.initialFolders = const [], this.initialWrite,
      this.pickFolder = _pickFolder, this.checkFolder = _checkFolder,
      this.tokenExpires, this.onRevokeToken})
      : super(key: key);

  @override
  State<ZhidieBridgeAuthorizeDialog> createState() => _AuthorizeState();
}

Future<String?> _pickFolder() =>
    FilePicker.platform.getDirectoryPath(dialogTitle: '选择允许访问的本机文件夹');

String _checkFolder(String path) =>
    bind.mainZhidieBridgeCheckFolder(path: path);

class _AuthorizeState extends State<ZhidieBridgeAuthorizeDialog> {
  late final _folders = [...widget.initialFolders];
  late bool? _write = widget.initialWrite;
  int _minutes = 60;
  String _tokenTtl = '1d';
  late DateTime? _tokenExpires = widget.tokenExpires;
  var _revokeError = '';
  String _error = '';

  Future<void> _add() async {
    final picked = await widget.pickFolder();
    if (picked == null || !mounted) return;
    String error = '无法使用这个文件夹';
    String? path;
    try {
      final json = jsonDecode(widget.checkFolder(picked));
      if (json is Map && json['path'] is String) {
        path = json['path'];
      } else if (json is Map && json['error'] is String) {
        error = json['error'];
      }
    } catch (_) {}
    setState(() {
      if (path == null) {
        _error = error;
      } else {
        _error = '';
        if (!_folders.contains(path)) _folders.add(path);
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    final sub = ZhidieColors.subText(context);
    final ready = _folders.isNotEmpty && _write != null;
    Widget heading(String text) => Padding(
        padding: const EdgeInsets.only(top: 18, bottom: 8),
        child: Text(text, style: TextStyle(fontSize: 14,
            fontWeight: FontWeight.w600, color: ZhidieColors.text(context))));
    Widget choice<T>(T value, T? group, String title, String? hint,
            ValueChanged<T> onTap) =>
        InkWell(
          borderRadius: BorderRadius.circular(10),
          onTap: () => onTap(value),
          child: Padding(
            padding: const EdgeInsets.symmetric(vertical: 4),
            child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
              Icon(value == group ? Icons.radio_button_checked
                      : Icons.radio_button_unchecked,
                  size: 18, color: value == group
                      ? ZhidieColors.accent(context) : sub),
              const SizedBox(width: 8),
              Expanded(child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start, children: [
                Text(title, style: TextStyle(fontSize: 13.5,
                    color: ZhidieColors.text(context))),
                if (hint != null)
                  Text(hint, style: TextStyle(fontSize: 12, color: sub)),
              ])),
            ]),
          ),
        );
    return zhidieDialogBlur(AlertDialog(
      scrollable: true,
      title: const Row(children: [
        ZhidieDialogIcon(icon: Icons.computer_outlined),
        SizedBox(width: 12),
        Flexible(child: Text('允许云电脑智能体操作本机')),
      ]),
      content: SizedBox(width: 480, child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Text('「${widget.deviceName}」上的 Claude Code / Codex 将能使用下面的本机文件夹。'
              '账号和智能体仍在云电脑上，本机不用登录。',
              style: TextStyle(fontSize: 12.5, height: 1.6, color: sub)),
          const SizedBox(height: 6),
          const Text(kZhidieBridgeDataNote, style: TextStyle(
              fontSize: 12.5, height: 1.6, color: ZhidieColors.orange)),
          heading('允许访问的文件夹'),
          for (final folder in _folders)
            Container(
              margin: const EdgeInsets.only(bottom: 6),
              padding: const EdgeInsets.only(left: 10),
              decoration: BoxDecoration(
                  color: ZhidieColors.text(context).withOpacity(.04),
                  borderRadius: BorderRadius.circular(8)),
              child: Row(children: [
                Icon(Icons.folder_outlined, size: 16, color: ZhidieColors.accent(context)),
                const SizedBox(width: 8),
                Expanded(child: Text(folder, maxLines: 1,
                    overflow: TextOverflow.ellipsis, style: _mono)),
                IconButton(
                    tooltip: '移除',
                    onPressed: () => setState(() => _folders.remove(folder)),
                    icon: Icon(Icons.close_rounded, size: 16, color: sub)),
              ]),
            ),
          Align(alignment: Alignment.centerLeft, child: TextButton.icon(
              onPressed: _add,
              icon: const Icon(Icons.create_new_folder_outlined, size: 17),
              label: Text(_folders.isEmpty ? '选择文件夹' : '再加一个文件夹'))),
          if (_error.isNotEmpty)
            Text(_error, style: const TextStyle(
                fontSize: 12.5, color: ZhidieColors.danger)),
          heading('权限'),
          choice<bool>(false, _write, '只读', '只能查看和搜索文件，不能修改，也不能运行命令',
              (v) => setState(() => _write = v)),
          choice<bool>(true, _write, '可改文件和运行命令（每次确认）',
              '每次写文件或运行命令前，本机都会弹窗让你确认',
              (v) => setState(() => _write = v)),
          heading('本次开放时长'),
          SizedBox(width: 340, child: ZhidieSegmented<int>(
            value: _minutes,
            options: const [(60, null, '1 小时'), (240, null, '4 小时'),
                (0, null, '断开云电脑前')],
            onPick: (v) => setState(() => _minutes = v),
          )),
          const SizedBox(height: 6),
          Text('到时间、断开云电脑或退出知迭时自动关闭，也可以随时「立即断开」。',
              style: TextStyle(fontSize: 12, color: sub)),
          heading('令牌有效期'),
          if (_tokenExpires != null) ...[
            Row(children: [
              Flexible(child: Text('这台云电脑已有有效令牌，到期 ${zhidieShortTime(_tokenExpires)}。'
                  '本机地址没变时会继续用它，下面选的有效期不生效；要换有效期，先作废它。',
                  style: TextStyle(fontSize: 12.5, height: 1.5, color: sub))),
              if (widget.onRevokeToken != null)
                TextButton(
                  style: TextButton.styleFrom(foregroundColor: ZhidieColors.danger),
                  onPressed: () async {
                    final error = await widget.onRevokeToken!();
                    if (error == null || !mounted) return;
                    setState(() {
                      _revokeError = error;
                      if (error.isEmpty) _tokenExpires = null;
                    });
                  },
                  child: const Text('立即作废')),
            ]),
            if (_revokeError.isNotEmpty)
              Text(_revokeError, style: const TextStyle(
                  fontSize: 12.5, color: ZhidieColors.danger)),
            const SizedBox(height: 6),
          ],
          SizedBox(width: 340, child: ZhidieSegmented<String>(
              value: _tokenTtl,
              options: const [('1h', null, '1 小时'), ('1d', null, '1 天'),
                  ('7d', null, '7 天'), ('30d', null, '30 天')],
              onPick: (v) => setState(() => _tokenTtl = v),
            )),
          const SizedBox(height: 6),
          Text('「立即断开」后令牌仍有效到期满，下次开放时不用重新配置；'
              '要让它马上失效，在令牌面板点「立即作废」。',
              style: TextStyle(fontSize: 12, color: sub)),
        ],
      )),
      actions: [
        OutlinedButton(onPressed: () => Navigator.of(context).pop(),
            child: const Text('取消')),
        FilledButton(
          onPressed: ready ? () => Navigator.of(context).pop(
              ZhidieBridgeGrant(List.of(_folders), _write!, _minutes, _tokenTtl)) : null,
          child: const Text('确认授权本机')),
      ],
    ));
  }
}

/// The standing notice while the bridge is on, or the reason it closed.
class ZhidieBridgeBanner extends StatelessWidget {
  final ZhidieBridge? bridge;
  const ZhidieBridgeBanner({Key? key, this.bridge}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    final bridge = this.bridge ?? ZhidieBridge.instance;
    return AnimatedBuilder(animation: bridge, builder: (context, _) {
      final status = bridge.status;
      if (status.on) {
        return Padding(padding: const EdgeInsets.only(bottom: 14),
          child: ZhidieBridgeBannerView(status: status,
            onAudit: () => showZhidieBridgeAudit(context),
            onStop: () async {
              if (await zhidieConfirmBridgeStop(context, status.peerId)) {
                bridge.stop(status.peerId);
              }
            }));
      }
      final reason = bridge.offReason;
      if (reason.isEmpty) return const SizedBox.shrink();
      return Padding(padding: const EdgeInsets.only(bottom: 14),
        child: ZhidieFrost(radius: 14, child: Padding(
          padding: const EdgeInsets.fromLTRB(14, 6, 6, 6),
          child: Row(children: [
            Icon(Icons.link_off_rounded, size: 17, color: ZhidieColors.subText(context)),
            const SizedBox(width: 8),
            Expanded(child: Text('本机桥已关闭：$reason',
                style: TextStyle(fontSize: 13, color: ZhidieColors.subText(context)))),
            IconButton(tooltip: '知道了', onPressed: bridge.dismissOffReason,
                icon: const Icon(Icons.close_rounded, size: 16)),
          ]),
        )));
    });
  }
}

class ZhidieBridgeBannerView extends StatelessWidget {
  final ZhidieBridgeStatus status;
  final VoidCallback onAudit, onStop;
  const ZhidieBridgeBannerView({Key? key, required this.status,
      required this.onAudit, required this.onStop}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    final sub = ZhidieColors.subText(context);
    final folders = status.folders.join('、');
    return ZhidieFrost(radius: 14, child: Container(
      decoration: BoxDecoration(
        borderRadius: BorderRadius.circular(14),
        border: Border.all(color: ZhidieColors.orange.withOpacity(.45)),
      ),
      padding: const EdgeInsets.fromLTRB(14, 8, 8, 8),
      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Row(children: [
          const Icon(Icons.shield_outlined, size: 17, color: ZhidieColors.orange),
          const SizedBox(width: 8),
          Expanded(child: Row(children: [
            Flexible(child: Text.rich(TextSpan(children: [
              const TextSpan(text: '云电脑智能体可访问本机：'),
              TextSpan(text: folders, style: const TextStyle(fontWeight: FontWeight.w600)),
            ]), maxLines: 1, overflow: TextOverflow.ellipsis,
                style: TextStyle(fontSize: 13, color: ZhidieColors.text(context)))),
            Text('  ｜  ${status.remainingText}',
                style: TextStyle(fontSize: 13, color: sub)),
          ])),
          TextButton(onPressed: onAudit, child: const Text('记录')),
          TextButton(
            onPressed: onStop,
            style: TextButton.styleFrom(foregroundColor: ZhidieColors.danger),
            child: const Text('立即断开')),
        ]),
        Padding(
          padding: const EdgeInsets.only(left: 25, bottom: 2),
          child: Text('${status.write ? '可改文件和运行命令（每次确认）' : '只读'}  ·  '
              '${status.ready ? _projectTip : '正在配置云电脑，完成后即可使用…'}',
              style: TextStyle(fontSize: 12, color: sub)),
        ),
      ]),
    ));
  }
}

class ZhidieBackgroundTasksView extends StatelessWidget {
  final List<ZhidieBackgroundTask> tasks;
  final ValueChanged<String> onStop;
  final VoidCallback onAudit;

  const ZhidieBackgroundTasksView({
    super.key, required this.tasks, required this.onStop, required this.onAudit,
  });

  @override
  Widget build(BuildContext context) {
    final sub = ZhidieColors.subText(context);
    return ZhidieFrost(radius: 14, child: Padding(
      padding: const EdgeInsets.fromLTRB(14, 4, 8, 8),
      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Row(children: [
          const Expanded(child: Text('后台任务', style: TextStyle(fontWeight: FontWeight.w600))),
          TextButton(onPressed: onAudit, child: const Text('记录')),
        ]),
        if (tasks.isEmpty)
          Text('还没有后台任务', style: TextStyle(color: sub, fontSize: 12))
        else
          ConstrainedBox(
            constraints: const BoxConstraints(maxHeight: 240),
            child: ListView.builder(
              primary: false,
              shrinkWrap: true,
              itemCount: tasks.length,
              itemBuilder: (context, index) {
                final task = tasks[index];
                return ListTile(
                  dense: true,
                  contentPadding: EdgeInsets.zero,
                  title: Text(task.name, maxLines: 1, overflow: TextOverflow.ellipsis),
                  subtitle: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                    Text(task.command, maxLines: 1, overflow: TextOverflow.ellipsis,
                        style: _mono.copyWith(color: sub)),
                    Text('${task.statusText} · 已运行 ${task.elapsedText}'),
                  ]),
                  trailing: task.running ? TextButton(
                    style: TextButton.styleFrom(foregroundColor: ZhidieColors.danger),
                    onPressed: () => onStop(task.id),
                    child: const Text('停止'),
                  ) : null,
                );
              },
            ),
          ),
      ]),
    ));
  }
}

class ZhidieBridgeAuditEntry {
  final DateTime? time;
  final String ip, tool, target, decision, error;
  final bool ok;
  final int? exitCode;

  ZhidieBridgeAuditEntry.fromJson(Map<String, dynamic> json)
      : time = _time(json['ts']),
        ip = '${json['ip'] ?? ''}',
        tool = '${json['tool'] ?? ''}',
        target = json['command'] is String ? json['command']
            : json['from'] is String ? '${json['from']} → ${json['to'] ?? ''}'
            : '${json['path'] ?? ''}',
        decision = '${json['decision'] ?? ''}',
        error = json['error'] is String ? json['error'] : '',
        ok = json['ok'] == true,
        exitCode = json['exit_code'] is num ? (json['exit_code'] as num).toInt() : null;

  static DateTime? _time(dynamic ts) {
    if (ts is num) {
      final ms = ts > 1e12 ? ts.toInt() : (ts * 1000).toInt();
      return DateTime.fromMillisecondsSinceEpoch(ms);
    }
    return ts is String ? DateTime.tryParse(ts)?.toLocal() : null;
  }
}

const _decisionText = {
  'auto': ('自动', ZhidieColors.teal),
  'allow': ('已允许', ZhidieColors.teal),
  'deny': ('已拒绝', ZhidieColors.danger),
  'timeout': ('超时拒绝', ZhidieColors.danger),
  'readonly': ('只读拒绝', ZhidieColors.orange),
  'out_of_scope': ('越界拒绝', ZhidieColors.danger),
  'unauthorized': ('未授权', ZhidieColors.danger),
};

/// 「立即断开」 closes the listener only; the token keeps working until it
/// expires, so the confirmation says until when.
Future<bool> zhidieConfirmBridgeStop(BuildContext context, String peerId) {
  final token = zhidieBridgeTokenFor(peerId);
  final until = token != null && token.active && token.expires != null
      ? zhidieShortTime(token.expires) : null;
  return zhidieConfirm(context, title: '立即断开本机桥？',
      text: until == null
          ? '断开后，云电脑上的智能体就不能再访问本机。已启动的后台任务会继续运行。'
          : '已启动的后台任务会继续运行。断开后令牌仍有效至 $until，如需停止这台云电脑的任务并作废令牌，请点「立即作废」。',
      action: '断开');
}

Future<void> showZhidieBridgeAudit(BuildContext context) {
  List<ZhidieBridgeAuditEntry> entries = const [];
  try {
    final json = jsonDecode(bind.mainZhidieBridgeAudit(limit: 200));
    if (json is List) {
      entries = [
        for (final item in json)
          if (item is Map<String, dynamic>) ZhidieBridgeAuditEntry.fromJson(item),
      ];
    }
  } catch (_) {}
  return showDialog<void>(context: context,
      barrierColor: zhidieDialogBarrierColor(Colors.black54),
      builder: (_) => ZhidieBridgeAuditDialog(entries: entries));
}

class ZhidieBridgeAuditDialog extends StatelessWidget {
  final List<ZhidieBridgeAuditEntry> entries;
  const ZhidieBridgeAuditDialog({Key? key, required this.entries}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    final sub = ZhidieColors.subText(context);
    String two(int v) => v.toString().padLeft(2, '0');
    String when(DateTime? t) => t == null ? '' :
        '${two(t.month)}-${two(t.day)} ${two(t.hour)}:${two(t.minute)}:${two(t.second)}';
    return zhidieDialogBlur(AlertDialog(
      title: const Row(children: [
        ZhidieDialogIcon(icon: Icons.receipt_long_outlined),
        SizedBox(width: 12),
        Flexible(child: Text('本机桥记录')),
      ]),
      content: SizedBox(width: 640, height: 420, child: entries.isEmpty
          ? Center(child: Text('还没有记录', style: TextStyle(color: sub)))
          : ListView.separated(
              itemCount: entries.length,
              separatorBuilder: (_, __) => Divider(height: 1,
                  color: ZhidieColors.text(context).withOpacity(.06)),
              itemBuilder: (context, i) {
                final e = entries[i];
                final (label, color) = _decisionText[e.decision] ?? (e.decision, sub);
                final result = e.error.isNotEmpty ? e.error
                    : e.exitCode != null ? '退出码 ${e.exitCode}'
                    : e.ok ? '成功' : '';
                return Padding(
                  padding: const EdgeInsets.symmetric(vertical: 8),
                  child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
                    SizedBox(width: 118, child: Text(when(e.time),
                        style: _mono.copyWith(fontSize: 12, color: sub))),
                    SizedBox(width: 128, child: Text(_toolName(e.tool),
                        style: const TextStyle(fontSize: 13))),
                    Expanded(child: Column(
                        crossAxisAlignment: CrossAxisAlignment.start, children: [
                      Text(e.target, maxLines: 3, overflow: TextOverflow.ellipsis,
                          style: _mono.copyWith(fontSize: 12,
                              color: ZhidieColors.text(context))),
                      if (result.isNotEmpty)
                        Text(result, style: TextStyle(fontSize: 12,
                            color: e.error.isNotEmpty ? ZhidieColors.danger : sub)),
                    ])),
                    const SizedBox(width: 10),
                    Text(label, style: TextStyle(fontSize: 12, color: color)),
                  ]),
                );
              })),
      actions: [
        OutlinedButton(onPressed: () => Navigator.of(context).pop(),
            child: const Text('关闭')),
      ],
    ));
  }
}

/// The per-cloud-PC choice between the agent working on the cloud PC (as
/// before) and working on this computer through the bridge.
class ZhidieBridgeModeSwitch extends StatelessWidget {
  final String deviceId, deviceName;
  final bool enabled;
  final ValueChanged<String> onError;
  final ZhidieBridge? bridge;
  const ZhidieBridgeModeSwitch({Key? key, required this.deviceId,
      required this.deviceName, required this.enabled, required this.onError,
      this.bridge}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    final bridge = this.bridge ?? ZhidieBridge.instance;
    return AnimatedBuilder(animation: bridge, builder: (context, _) {
      final local = bridge.activeFor(deviceId);
      final elsewhere = bridge.status.on && !local;
      Future<void> pick(bool toLocal) async {
        if (toLocal == local) return;
        if (!toLocal) {
          if (await zhidieConfirmBridgeStop(context, deviceId)) bridge.stop(deviceId);
          return;
        }
        final token = zhidieBridgeTokenFor(deviceId);
        final grant = await showDialog<ZhidieBridgeGrant>(context: context,
            barrierColor: zhidieDialogBarrierColor(Colors.black54),
            builder: (dialog) => ZhidieBridgeAuthorizeDialog(deviceName: deviceName,
                tokenExpires: token != null && token.active ? token.expires : null,
                onRevokeToken: () async => await zhidieConfirmTokenRevoke(dialog)
                    ? bind.mainZhidieBridgeTokenRevoke(peerId: deviceId) : null));
        if (grant == null) return;
        final error = bridge.start(deviceId, grant);
        if (error.isNotEmpty) onError(error);
      }
      return ZhidieBridgeModeView(
        local: local,
        onPick: enabled && !elsewhere ? pick : null,
        hint: elsewhere ? '本机正被另一台云电脑使用，先在那台断开' : null,
      );
    });
  }
}

class ZhidieBridgeModeView extends StatelessWidget {
  final bool local;
  final ValueChanged<bool>? onPick;
  final String? hint;
  const ZhidieBridgeModeView(
      {Key? key, required this.local, this.onPick, this.hint})
      : super(key: key);

  @override
  Widget build(BuildContext context) {
    final sub = ZhidieColors.subText(context);
    return Padding(
      padding: const EdgeInsets.only(top: 10),
      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Row(children: [
          Text('智能体操作', style: TextStyle(fontSize: 12.5, color: sub)),
          const SizedBox(width: 10),
          SizedBox(width: 280, child: ZhidieSegmented<bool>(
            value: local,
            options: const [(false, Icons.cloud_outlined, '云电脑'),
                (true, Icons.laptop_windows_outlined, '本机')],
            onPick: onPick,
          )),
        ]),
        if (hint != null)
          Padding(padding: const EdgeInsets.only(top: 4),
            child: Text(hint!, style: TextStyle(fontSize: 12, color: sub))),
      ]),
    );
  }
}

class ZhidieSegmented<T> extends StatelessWidget {
  final T value;
  final List<(T, IconData?, String)> options;
  final ValueChanged<T>? onPick;
  const ZhidieSegmented({Key? key, required this.value, required this.options,
      this.onPick}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    final sub = ZhidieColors.subText(context);
    final dark = ZhidieColors.isDark(context);
    Widget option((T, IconData?, String) o) {
      final (v, icon, label) = o;
      final selected = v == value;
      return Expanded(child: InkWell(
        borderRadius: BorderRadius.circular(9),
        onTap: onPick == null ? null : () => onPick!(v),
        child: AnimatedContainer(
          duration: const Duration(milliseconds: 160),
          padding: const EdgeInsets.symmetric(vertical: 7),
          decoration: BoxDecoration(
            borderRadius: BorderRadius.circular(9),
            color: selected ? Colors.white.withOpacity(dark ? .14 : .92) : null,
            boxShadow: selected ? [BoxShadow(color: ZhidieColors.ink
                .withOpacity(dark ? .25 : .08), blurRadius: 6,
                offset: const Offset(0, 2))] : null,
          ),
          child: Row(mainAxisAlignment: MainAxisAlignment.center, children: [
            if (icon != null) ...[
              Icon(icon, size: 15, color: selected ? ZhidieColors.accent(context) : sub),
              const SizedBox(width: 6),
            ],
            Text(label, style: TextStyle(fontSize: 12.5,
                fontWeight: selected ? FontWeight.w600 : FontWeight.w400,
                color: selected ? ZhidieColors.text(context) : sub)),
          ]),
        ),
      ));
    }
    return Opacity(
      opacity: onPick == null ? .55 : 1,
      child: Container(
        padding: const EdgeInsets.all(3),
        decoration: BoxDecoration(
          borderRadius: BorderRadius.circular(11),
          color: ZhidieColors.text(context).withOpacity(dark ? .10 : .06),
        ),
        child: Row(children: [for (final o in options) option(o)]),
      ),
    );
  }
}

import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart' show listEquals;
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../common.dart';
import '../models/platform_model.dart' show bind;
import 'zhidie_platform.dart';
import 'zhidie_account_password.dart';
import 'zhidie_clipboard.dart';
import 'zhidie_glass.dart';
import 'zhidie_lan.dart' show zhidieRejoinWindowsLan;
import 'zhidie_theme.dart';

/// 增值项：虚拟局域网（lan）和云端智能体（agent）。平台按客户当前租约开通，
/// 员工账号不受限制。这里只决定显示原页面还是介绍页，真正的放行由平台判断。
/// servers = 服务器直连，随虚拟局域网开通（开了智能体也算）。
enum ZhidieAddon { lan, agent, servers }

class ZhidieAddonState {
  final bool known;
  final bool staff;
  final bool lan;
  final bool agent;
  final bool macAgentDesktop;
  final String wechat;
  final String text;
  final Uint8List? qr;

  const ZhidieAddonState({
    this.known = false,
    this.staff = false,
    this.lan = false,
    this.agent = false,
    this.macAgentDesktop = false,
    this.wechat = '',
    this.text = '',
    this.qr,
  });

  /// Unknown (old platform, network error) shows the original page: the
  /// platform still refuses what is not opened.
  bool allows(ZhidieAddon addon) =>
      !known || staff || (addon == ZhidieAddon.agent ? agent : lan || agent);
}

class ZhidieAddons {
  static final state = ValueNotifier<ZhidieAddonState>(const ZhidieAddonState());
  static String? _stateToken;
  static String? _runningToken;
  static Future<bool>? _running;

  // A previous login's result can still be visible while the new one loads.
  static bool get hasCurrentRole => state.value.known &&
      _stateToken != 'Bearer ' && _stateToken == getHttpHeaders()['Authorization'];

  // The username notification can precede token storage or be absent on re-login.
  static void refreshAfterLogin() {
    if (isWindows) unawaited(zhidieRejoinWindowsLan());
    if (zhidieAgentOnMac && !bind.isIncomingOnly()) unawaited(refresh());
  }

  /// One request per login; a request for an earlier login never answers for the current one.
  static Future<bool> refresh() {
    final token = getHttpHeaders()['Authorization'];
    if (_running != null && _runningToken == token) return _running!;
    _runningToken = token;
    late final Future<bool> run;
    run = _fetch(token).whenComplete(() {
      if (identical(_running, run)) _running = null;
    });
    return _running = run;
  }

  static bool _set(String? token, ZhidieAddonState value) {
    if (getHttpHeaders()['Authorization'] != token) return false;
    final current = state.value;
    if (_stateToken == token && current.known == value.known &&
        current.staff == value.staff && current.lan == value.lan &&
        current.agent == value.agent && current.wechat == value.wechat &&
        current.macAgentDesktop == value.macAgentDesktop &&
        current.text == value.text && listEquals(current.qr, value.qr)) {
      return true;
    }
    if (isWindows && _stateToken != token && value.known) {
      unawaited(zhidieRejoinWindowsLan());
    }
    _stateToken = token;
    state.value = value;
    return true;
  }

  /// A failed check keeps what this login already knew, so a network blip
  /// neither hides an opened tool nor opens a closed one.
  static bool _failed(String? token) {
    if (_stateToken != token) _set(token, const ZhidieAddonState());
    return false;
  }

  static Future<bool> _fetch(String? token) async {
    if (token == null || token == 'Bearer ') {
      _set(token, const ZhidieAddonState(known: true));
      return false;
    }
    try {
      final response = await zhidieAccountHttps('GET', '/zhidie/account/addons',
          headers: {...getHttpHeaders(), 'Authorization': token});
      if (response.statusCode != 200) return _failed(token);
      final body = jsonDecode(decode_http_response(response));
      if (body is! Map || body['error'] != null) return _failed(token);
      // 发布状态只来自同一份账号汇总。旧平台缺少此字段时保持关闭，不回退到设备列表。
      final desktops = body['agent_desktop'];
      final contact = body['contact'] is Map ? body['contact'] as Map : const {};
      Uint8List? qr;
      final raw = contact['qr_png'];
      if (raw is String && raw.isNotEmpty) {
        try {
          qr = base64Decode(raw);
        } catch (_) {}
      }
      return _set(token, ZhidieAddonState(
        known: true,
        staff: body['staff'] == true,
        lan: body['lan'] == true,
        agent: body['agent'] == true,
        macAgentDesktop: zhidieAgentOnMac && desktops is List &&
            desktops.every((item) => item is String) && desktops.contains('macos-arm64'),
        wechat: contact['wechat'] is String ? contact['wechat'] as String : '',
        text: contact['text'] is String ? contact['text'] as String : '',
        qr: qr,
      ));
    } catch (_) {
      return _failed(token);
    }
  }
}

class _Point {
  final IconData icon;
  final String title;
  final String body;
  const _Point(this.icon, this.title, this.body);
}

class _Copy {
  final String title;
  final String pitch;
  final List<(String, String)> flow;
  final List<_Point> points;
  final List<String> steps;
  final String image;
  final String caption;
  final String? note;
  const _Copy({
    required this.title,
    required this.pitch,
    required this.flow,
    required this.points,
    required this.steps,
    required this.image,
    required this.caption,
    this.note,
  });
}

const _agentCopy = _Copy(
  title: '云端智能体',
  pitch: 'AI 在云电脑上一直替你干活，电脑、手机随时派任务，还能直接用你电脑上的软件和文件。',
  flow: [
    ('你的电脑或手机', '派任务、看进度'),
    ('云电脑上的智能体', '一直在线，你关机它也不停'),
    ('你电脑上的软件和文件', '经本机桥，只在你授权的范围内'),
  ],
  points: [
    _Point(Icons.nightlight_round, '合上电脑，任务照跑',
        '智能体跑在云电脑上。断网、关机都不影响，回来直接看结果。'),
    _Point(Icons.verified_outlined, '官方原版模型',
        '用你自己的官方账号直连官方服务，不走第三方中转。'),
    _Point(Icons.folder_open_outlined, '直接用你电脑上的软件',
        '开启本机桥，智能体能运行你电脑上的软件和命令、读写你选的文件夹。权限和时长由你定，一键全关。'),
  ],
  steps: [
    '在「云端智能体」页打开独立软件「知迭智能体」',
    '远程进云电脑，登录你自己的 AI 账号',
    '在「知迭智能体」里选择一台云电脑并开始使用',
  ],
  image: '',
  caption: '',
  note: '开通后附带虚拟局域网。支持 Claude Code、Codex 等智能体。',
);

const _lanCopy = _Copy(
  title: '虚拟局域网',
  pitch: '给你的电脑和云电脑拉一条私有专线：从本机直接打开云电脑的共享文件夹、远程桌面，局域网联机也能用。',
  flow: [],
  points: [
    _Point(Icons.lan_outlined, '从本机访问云电脑',
        '用 100.88 开头的地址，访问云电脑上的共享文件夹、远程桌面和你在上面跑的服务。'),
    _Point(Icons.shield_outlined, '只有你自己的设备',
        '每位客户一张独立的私有网络，别人看不到，也连不进来。'),
    _Point(Icons.toggle_on_outlined, '开关一开就通',
        '不用配 VPN、端口转发和路由器，在知迭里打开开关即可。'),
    _Point(Icons.speed_rounded, '专属中继，为国内网络优化',
        '连接云电脑时可通过知迭自建的中继传输数据。实际延迟和传输速度取决于网络状况。'),
  ],
  steps: [
    '左侧「虚拟局域网」打开开关',
    '复制设备地址，在文件管理器里输入 \\\\地址 或直接连接',
  ],
  image: 'assets/zhidie_addon_lan.webp',
  caption: '每台设备的地址一目了然，点「复制」即可',
);

const _serversCopy = _Copy(
  title: '服务器直连',
  pitch: '让云电脑经 SSH 连上你的服务器。',
  flow: [],
  points: [
    _Point(Icons.terminal_rounded, '用 SSH 连接服务器',
        '在云电脑的终端里运行 SSH 命令即可连接。如果桌面快捷方式创建成功，也可以双击它连接。'),
    _Point(Icons.key_outlined, '只用密钥登录',
        '云电脑为每台服务器单独生成密钥，删掉服务器时密钥一起删。'),
  ],
  steps: [
    '左侧「服务器直连」里填服务器地址和用户名',
    '在服务器上运行页面给出的一行命令，加上云电脑的公钥',
    '点「测试连接」，连通后在云电脑的终端里运行页面显示的 SSH 命令',
  ],
  image: '',
  caption: '',
  note: '服务器直连随虚拟局域网一起开通。',
);

/// Shown in place of the 虚拟局域网 / 云端智能体 page for customers who have
/// not opened the add-on.
class ZhidieAddonIntro extends StatefulWidget {
  final ZhidieAddon addon;
  const ZhidieAddonIntro({Key? key, required this.addon}) : super(key: key);

  @override
  State<ZhidieAddonIntro> createState() => _ZhidieAddonIntroState();
}

class _ZhidieAddonIntroState extends State<ZhidieAddonIntro> {
  bool _checking = false;

  Future<void> _recheck() async {
    setState(() => _checking = true);
    final refreshed = await ZhidieAddons.refresh();
    if (!mounted) return;
    setState(() => _checking = false);
    if (!refreshed) {
      showToast('无法查询开通状态，请检查网络后点刷新');
    } else if (!ZhidieAddons.state.value.allows(widget.addon)) {
      showToast('还没有开通，开通后再点一次即可');
    }
  }

  @override
  Widget build(BuildContext context) {
    if (widget.addon == ZhidieAddon.agent && !zhidieAgentSupported) {
      return const SizedBox.shrink();
    }
    final copy = switch (widget.addon) {
      ZhidieAddon.agent => _agentCopy,
      ZhidieAddon.lan => _lanCopy,
      ZhidieAddon.servers => _serversCopy,
    };
    final text = ZhidieColors.text(context);
    final sub = ZhidieColors.caption(context);
    final accent = ZhidieColors.accent(context);
    return LayoutBuilder(builder: (context, box) {
      final wide = box.maxWidth >= 680;
      final horizontalSteps = box.maxWidth >= 900;
      final compact = horizontalSteps && widget.addon == ZhidieAddon.agent;
      final gap = SizedBox(height: compact ? 12 : 16);
      return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
        Row(children: [
          Text(copy.title, style: Theme.of(context).textTheme.headlineSmall),
          const SizedBox(width: 10),
          Container(
            padding: const EdgeInsets.symmetric(horizontal: 9, vertical: 3),
            decoration: BoxDecoration(
              gradient: ZhidieColors.gradient(context),
              borderRadius: BorderRadius.circular(20),
            ),
            child: const Text('增值服务', style: TextStyle(
                fontSize: 11, color: Colors.white, fontWeight: FontWeight.w600)),
          ),
        ]),
        const SizedBox(height: 8),
        Text(copy.pitch, style: TextStyle(fontSize: 14, height: 1.6, color: text)),
        gap,
        if (copy.flow.isNotEmpty) ...[
          _flow(context, copy, wide),
          gap,
        ],
        _points(context, copy, wide),
        gap,
        ZhidieFrost(radius: 16, child: Padding(
          padding: EdgeInsets.symmetric(horizontal: 16, vertical: compact ? 12 : 16),
          child: copy.image.isEmpty
              ? _steps(context, copy, horizontal: horizontalSteps)
              : wide
              ? Row(children: [
                  Expanded(child: _steps(context, copy)),
                  const SizedBox(width: 16),
                  Expanded(child: _shot(context, copy)),
                ])
              : Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
                  _steps(context, copy),
                  const SizedBox(height: 12),
                  _shot(context, copy),
                ]),
        )),
        if (widget.addon != ZhidieAddon.lan) ...[
          gap,
          _servers(context, wide, compact: compact),
        ],
        if (copy.note != null) ...[
          const SizedBox(height: 10),
          Text(copy.note!, style: TextStyle(fontSize: 12, height: 1.5, color: sub)),
        ],
        gap,
        ValueListenableBuilder<ZhidieAddonState>(
          valueListenable: ZhidieAddons.state,
          builder: (context, state, _) => _contact(context, state, accent, sub),
        ),
      ]);
    });
  }

  Widget _flow(BuildContext context, _Copy copy, bool wide) {
    final sub = ZhidieColors.caption(context);
    final accent = ZhidieColors.accent(context);
    Widget node((String, String) item, int index) {
      final middle = index == 1;
      return Container(
        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
        decoration: BoxDecoration(
          gradient: middle ? ZhidieColors.gradient(context) : null,
          color: middle ? null : ZhidieColors.card(context).withOpacity(.65),
          borderRadius: BorderRadius.circular(12),
          border: middle ? null : Border.all(color: accent.withOpacity(0.35)),
        ),
        child: Column(mainAxisAlignment: MainAxisAlignment.center,
            mainAxisSize: MainAxisSize.min, children: [
          Text(item.$1, textAlign: TextAlign.center, style: TextStyle(
              fontSize: 13, fontWeight: FontWeight.w700,
              color: middle ? Colors.white : ZhidieColors.text(context))),
          const SizedBox(height: 2),
          Text(item.$2, textAlign: TextAlign.center, style: TextStyle(
              fontSize: 12, color: middle ? Colors.white.withOpacity(.90) : sub)),
        ]),
      );
    }

    final arrow = Icon(wide ? Icons.arrow_forward_rounded : Icons.arrow_downward_rounded,
        size: 18, color: accent);
    final nodes = [for (var i = 0; i < copy.flow.length; i++) node(copy.flow[i], i)];
    if (!wide) {
      return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
        nodes[0], Center(child: arrow), nodes[1], Center(child: arrow), nodes[2],
      ]);
    }
    return IntrinsicHeight(child: Row(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      Expanded(child: nodes[0]),
      Padding(padding: const EdgeInsets.symmetric(horizontal: 6), child: arrow),
      Expanded(child: nodes[1]),
      Padding(padding: const EdgeInsets.symmetric(horizontal: 6), child: arrow),
      Expanded(child: nodes[2]),
    ]));
  }

  Widget _points(BuildContext context, _Copy copy, bool wide) {
    final sub = ZhidieColors.caption(context);
    final accent = ZhidieColors.accent(context);
    Widget card(_Point point) => ZhidieFrost(radius: 16, child: Padding(
          padding: const EdgeInsets.all(12),
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Row(children: [
              Icon(point.icon, size: 20, color: accent),
              const SizedBox(width: 8),
              Expanded(child: Text(point.title, style: TextStyle(fontSize: 14,
                  fontWeight: FontWeight.w700, color: ZhidieColors.text(context)))),
            ]),
            const SizedBox(height: 6),
            Text(point.body, style: TextStyle(fontSize: 13, height: 1.5, color: sub)),
          ]),
        ));
    if (!wide) {
      return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
        for (final (i, point) in copy.points.indexed) ...[
          if (i > 0) const SizedBox(height: 12),
          card(point),
        ],
      ]);
    }
    // Three points sit in one row; four go two by two so each card keeps its width.
    final perRow = copy.points.length == 4 ? 2 : copy.points.length;
    Widget row(List<_Point> points) =>
        IntrinsicHeight(child: Row(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          for (var i = 0; i < points.length; i++) ...[
            if (i > 0) const SizedBox(width: 12),
            Expanded(flex: copy.points.length == 2 && i == 0 ? 4 : 3,
                child: card(points[i])),
          ],
        ]));
    return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      for (var i = 0; i < copy.points.length; i += perRow) ...[
        if (i > 0) const SizedBox(height: 12),
        row(copy.points.sublist(i, (i + perRow).clamp(0, copy.points.length))),
      ],
    ]);
  }

  Widget _steps(BuildContext context, _Copy copy, {bool horizontal = false}) {
    final accent = ZhidieColors.accentText(context);
    final number = ZhidieColors.isDark(context) ? ZhidieColors.darkOnAccent : Colors.white;
    Widget step(int i) => Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
      Container(
        width: 20, height: 20, alignment: Alignment.center,
        decoration: BoxDecoration(color: accent, shape: BoxShape.circle),
        child: Text('${i + 1}', style: TextStyle(
            fontSize: 12, color: number, fontWeight: FontWeight.w700)),
      ),
      const SizedBox(width: 8),
      Expanded(child: Text(copy.steps[i], style: TextStyle(fontSize: 13,
          height: 1.5, color: ZhidieColors.text(context)))),
    ]);
    return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      Text('怎么用', style: Theme.of(context).textTheme.titleMedium),
      const SizedBox(height: 12),
      if (horizontal)
        Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
          for (var i = 0; i < copy.steps.length; i++) ...[
            if (i > 0) const SizedBox(width: 12),
            Expanded(child: step(i)),
          ],
        ])
      else
        for (var i = 0; i < copy.steps.length; i++) ...[
          if (i > 0) const SizedBox(height: 12),
          step(i),
        ],
    ]);
  }

  /// 智能体经 SSH 操作服务器；没有服务器的，知迭提供计算服务器。
  Widget _servers(BuildContext context, bool wide, {required bool compact}) {
    final computeOnly = widget.addon == ZhidieAddon.servers;
    final dark = ZhidieColors.isDark(context);
    final text = ZhidieColors.text(context);
    final sub = ZhidieColors.caption(context);
    final accent = ZhidieColors.accent(context);
    Widget line(IconData icon, String title, String body) => Padding(
          padding: EdgeInsets.only(bottom: compact ? 8 : 10),
          child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Icon(icon, size: 18, color: accent),
            const SizedBox(width: 8),
            Expanded(child: Text.rich(TextSpan(children: [
              TextSpan(text: '$title  ', style: TextStyle(fontSize: 13,
                  fontWeight: FontWeight.w700, color: text)),
              TextSpan(text: body, style: TextStyle(fontSize: 13, height: 1.5, color: sub)),
            ]))),
          ]),
        );
    final photo = Column(children: [
      ClipRRect(
        borderRadius: BorderRadius.circular(12),
        child: Stack(children: [
          ConstrainedBox(
            constraints: BoxConstraints(
                maxHeight: computeOnly ? 152 : wide && !compact ? 208 : 180),
            child: Image.asset('assets/zhidie_addon_server.webp', fit: BoxFit.cover,
                width: double.infinity,
                errorBuilder: (_, __, ___) => const SizedBox.shrink()),
          ),
          Positioned(right: 8, bottom: 8, child: Container(
            padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
            decoration: BoxDecoration(color: Colors.black45,
                borderRadius: BorderRadius.circular(6)),
            child: const Text('示意图', style: TextStyle(fontSize: 10, color: Colors.white)),
          )),
        ]),
      ),
    ]);
    final info = Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      Container(
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 3),
        decoration: BoxDecoration(color: (dark ? accent : ZhidieColors.orange).withOpacity(.12),
            borderRadius: BorderRadius.circular(20)),
        child: Text('不止云电脑 · 计算服务器', style: TextStyle(fontSize: 12,
            fontWeight: FontWeight.w600, color: dark ? accent : ZhidieColors.warningText(context))),
      ),
      const SizedBox(height: 8),
      Text(computeOnly ? '没有服务器？用知迭计算服务器' : '让智能体去服务器上干活',
          style: TextStyle(fontSize: 16, fontWeight: FontWeight.w700, color: text)),
      const SizedBox(height: 10),
      if (!computeOnly) ...[
        line(Icons.dns_outlined, '添加一次就能用',
            '在左侧「服务器直连」里添加服务器，智能体就能直接上去写脚本、跑任务、部署、查日志。'),
        line(Icons.key_outlined, '只用密钥登录',
            '云电脑为每台服务器单独生成密钥，删掉服务器时密钥一起删。'),
      ],
      line(Icons.bolt_rounded, computeOnly ? '重活交给它' : '没有服务器？我们提供',
          zhidieAgentEnabled
              ? '跑模型、做仿真、批量处理数据，交给知迭计算服务器。智能体全程辅助：写脚本、提交任务、盯进度，算完把结果整理给你。'
              : '跑模型、做仿真、批量处理数据，交给知迭计算服务器。'),
      Text('联系客服开通，按你的用途沟通方案。', style: TextStyle(fontSize: 13,
          fontWeight: FontWeight.w600, color: ZhidieColors.accentText(context))),
    ]);
    return Container(
      padding: EdgeInsets.symmetric(horizontal: 16, vertical: compact ? 12 : 16),
      decoration: BoxDecoration(
        color: ZhidieColors.card(context).withOpacity(.55),
        borderRadius: BorderRadius.circular(16),
        border: Border.all(color: dark ? ZhidieColors.darkBorder : ZhidieColors.orange.withOpacity(.28)),
      ),
      child: wide
          ? Row(crossAxisAlignment: CrossAxisAlignment.center, children: [
              Expanded(flex: compact ? 7 : 3, child: info),
              const SizedBox(width: 16),
              Expanded(flex: compact ? 3 : 2, child: photo),
            ])
          : Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
              photo,
              const SizedBox(height: 12),
              info,
            ]),
    );
  }

  Widget _shot(BuildContext context, _Copy copy) => Column(children: [
        ClipRRect(
          borderRadius: BorderRadius.circular(10),
          child: ConstrainedBox(
            constraints: const BoxConstraints(maxHeight: 224),
            child: Image.asset(copy.image, fit: BoxFit.contain,
                errorBuilder: (_, __, ___) => const SizedBox.shrink()),
          ),
        ),
        const SizedBox(height: 6),
        Text(copy.caption, style: TextStyle(fontSize: 12,
            color: ZhidieColors.caption(context))),
      ]);

  Widget _contact(BuildContext context, ZhidieAddonState state, Color accent, Color sub) {
    final hint = state.text.isNotEmpty ? state.text : '加客服微信，或在客服群里说一声，客服会为你开通。';
    final qr = state.qr == null ? null : ClipRRect(
      borderRadius: BorderRadius.circular(8),
      child: Container(
        color: Colors.white, padding: const EdgeInsets.all(4),
        child: Image.memory(state.qr!, width: 104, height: 104,
            errorBuilder: (_, __, ___) => const SizedBox.shrink()),
      ),
    );
    final recheck = TextButton(
      onPressed: _checking ? null : _recheck,
      style: TextButton.styleFrom(foregroundColor: ZhidieColors.accentText(context)),
      child: _checking
          ? const SizedBox(width: 14, height: 14,
              child: CircularProgressIndicator(strokeWidth: 2))
          : const Text('已开通？刷新'),
    );
    final info = Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      Text('联系客服或客服群开通', style: TextStyle(fontSize: 16,
          fontWeight: FontWeight.w700, color: ZhidieColors.text(context))),
      const SizedBox(height: 4),
      Text(hint, style: TextStyle(fontSize: 13, height: 1.5, color: sub)),
      const SizedBox(height: 10),
      Wrap(spacing: 10, runSpacing: 8, crossAxisAlignment: WrapCrossAlignment.center, children: [
        if (state.wechat.isNotEmpty) ...[
          SelectableText.rich(TextSpan(children: [
            TextSpan(text: '客服微信  ', style: TextStyle(fontSize: 13, color: sub)),
            TextSpan(text: state.wechat, style: TextStyle(fontSize: 15,
                fontWeight: FontWeight.w700, color: ZhidieColors.text(context))),
          ])),
          FilledButton.icon(
            onPressed: () => zhidieCopyText(context, state.wechat,
                '已复制客服微信号，去微信里添加吧'),
            icon: const Icon(Icons.copy_rounded, size: 16),
            label: const Text('复制微信号'),
          ),
        ] else
          Text('请联系为你开通云电脑的客服。', style: TextStyle(fontSize: 13,
              color: ZhidieColors.text(context))),
        recheck,
      ]),
    ]);
    return Container(
      padding: const EdgeInsets.all(16),
      decoration: BoxDecoration(
        borderRadius: BorderRadius.circular(16),
        color: accent.withOpacity(0.08),
        border: Border.all(color: accent.withOpacity(0.3)),
      ),
      child: LayoutBuilder(builder: (context, box) => box.maxWidth >= 460
          ? Row(children: [
              if (qr != null) ...[qr, const SizedBox(width: 16)],
              Expanded(child: info),
            ])
          : Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
              if (qr != null) ...[qr, const SizedBox(height: 12)],
              info,
            ])),
    );
  }
}

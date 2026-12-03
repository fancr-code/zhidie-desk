import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:get/get.dart';

import '../common.dart';
import '../common/formatter/id_formatter.dart';
import '../common/widgets/login.dart';
import '../common/widgets/peer_card.dart';
import '../desktop/pages/desktop_tab_page.dart';
import '../models/ab_model.dart';
import '../models/peer_model.dart';
import '../models/peer_tab_model.dart';
import '../models/platform_model.dart';
import 'zhidie_expiry.dart';
import 'zhidie_install.dart';
import 'zhidie_lan.dart';
import 'zhidie_theme.dart';

const _kQueryOnlinesEvent = 'callback_query_onlines';
const _kOnlineHandlerName = 'zhidie cloud pc';
const _kQueryOnlinesInterval = Duration(seconds: 6);
const double _kCloudPcCardHeight = 176;

/// 我的云电脑: the peers of the logged-in user's address book as cards.
class ZhidieCloudPcPage extends StatefulWidget {
  const ZhidieCloudPcPage({Key? key}) : super(key: key);

  @override
  State<ZhidieCloudPcPage> createState() => _ZhidieCloudPcPageState();
}

class _ZhidieCloudPcPageState extends State<ZhidieCloudPcPage> {
  final TextEditingController _search = TextEditingController();
  final RxString _searchText = ''.obs;
  final Set<String> _online = {};
  final Set<String> _offline = {};
  final RxInt _onlineVersion = 0.obs;
  Set<String> _lastQueried = {};
  List<String> _currentIds = [];
  Timer? _timer;

  @override
  void initState() {
    super.initState();
    platformFFI.registerEventHandler(
        _kQueryOnlinesEvent, _kOnlineHandlerName, _onQueryOnlines,
        replace: true);
    _timer = Timer.periodic(_kQueryOnlinesInterval, (_) => _queryOnlines());
  }

  @override
  void dispose() {
    _timer?.cancel();
    platformFFI.unregisterEventHandler(
        _kQueryOnlinesEvent, _kOnlineHandlerName);
    _search.dispose();
    super.dispose();
  }

  Future<void> _onQueryOnlines(Map<String, dynamic> evt) async {
    if (!mounted) return;
    final onlines = (evt['onlines'] ?? '').toString().split(',');
    final offlines = (evt['offlines'] ?? '').toString().split(',');
    for (final id in onlines) {
      if (id.isEmpty) continue;
      _online.add(id);
      _offline.remove(id);
    }
    for (final id in offlines) {
      if (id.isEmpty) continue;
      _offline.add(id);
      _online.remove(id);
    }
    _onlineVersion.value++;
  }

  void _queryOnlines() {
    if (!mounted || _currentIds.isEmpty) return;
    bind.queryOnlines(ids: List<String>.from(_currentIds));
  }

  void _onPeersChanged(List<Peer> peers) {
    _currentIds = peers.map((e) => e.id).toList();
    final ids = _currentIds.toSet();
    if (setEquals(ids, _lastQueried)) return;
    _lastQueried = ids;
    Future.microtask(_queryOnlines);
  }

  void _refresh() {
    if (gFFI.userModel.networkError.isNotEmpty) {
      gFFI.userModel.refreshCurrentUser();
    } else {
      gFFI.abModel.pullAb(force: ForcePullAb.listAndCurrent, quiet: false);
    }
    _queryOnlines();
  }

  bool? _isOnline(String id) {
    if (_online.contains(id)) return true;
    if (_offline.contains(id)) return false;
    return null;
  }

  @override
  Widget build(BuildContext context) {
    return Container(
      color: ZhidieColors.page(context),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          _buildHeader(context),
          const ZhidieInstallBanner(),
          Expanded(child: _buildBody(context)),
        ],
      ),
    );
  }

  Widget _buildHeader(BuildContext context) {
    const padding = EdgeInsets.fromLTRB(24, 12, 24, 16);
    return ClipRect(
      clipper: const _HeaderShadowClipper(),
      child: Container(
        padding: padding,
        decoration: BoxDecoration(
          color: ZhidieColors.card(context),
          boxShadow: ZhidieColors.cardShadow(context),
        ),
        child: LayoutBuilder(builder: (context, constraints) {
          final width = constraints.maxWidth + padding.horizontal;
          final compact = width < 760;
          final stacked = width < 520;
          final search = TextField(
            controller: _search,
            onChanged: (v) => _searchText.value = v,
            decoration: InputDecoration(
              hintText: '搜索名称或 ID',
              prefixIcon: const Icon(Icons.search, size: 20),
              contentPadding:
                  const EdgeInsets.symmetric(horizontal: 10, vertical: 10),
              suffixIcon: Obx(() => _searchText.value.isEmpty
                  ? const SizedBox.shrink()
                  : IconButton(
                      icon: const Icon(Icons.close, size: 18),
                      tooltip: '清除',
                      onPressed: () {
                        _search.clear();
                        _searchText.value = '';
                      },
                    )),
            ),
          );
          return Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              Row(
                children: [
                  const ZhidieBrandTitle(logoSize: 34, fontSize: 18),
                  const Spacer(),
                  if (!stacked) ...[
                    _buildAbSelector(context),
                    Flexible(
                      flex: 2,
                      child: ConstrainedBox(
                        constraints:
                            BoxConstraints(maxWidth: compact ? 200 : 240),
                        child: search,
                      ),
                    ),
                    const SizedBox(width: 12),
                  ],
                  const ZhidieLanButton(),
                  Obx(() {
                    final loading = gFFI.abModel.currentAbLoading.value;
                    final icon = loading
                        ? const SizedBox(
                            width: 16,
                            height: 16,
                            child: CircularProgressIndicator(strokeWidth: 2),
                          )
                        : const Icon(Icons.refresh, size: 18);
                    return compact
                        ? IconButton(
                            tooltip: '刷新',
                            onPressed: loading ? null : _refresh,
                            icon: icon,
                            color: ZhidieColors.accent(context),
                          )
                        : TextButton.icon(
                            onPressed: loading ? null : _refresh,
                            icon: icon,
                            label: const Text('刷新'),
                            style: TextButton.styleFrom(
                              foregroundColor: ZhidieColors.accent(context),
                            ),
                          );
                  }),
                  if (!bind.isDisableSettings())
                    IconButton(
                      tooltip: '设置',
                      icon: Icon(Icons.settings_outlined,
                          color: ZhidieColors.subText(context)),
                      onPressed: () => DesktopTabPage.onAddSetting(),
                    ),
                  const SizedBox(width: 4),
                  _buildUserMenu(context, compact: compact),
                ],
              ),
              if (stacked) ...[
                const SizedBox(height: 12),
                Row(
                  children: [
                    _buildAbSelector(context),
                    Expanded(child: search),
                  ],
                ),
              ],
            ],
          );
        }),
      ),
    );
  }

  Widget _buildAbSelector(BuildContext context) {
    return Obx(() {
      final ab = gFFI.abModel;
      final names = ab.addressbooks.keys.toList();
      if (names.length <= 1) return const SizedBox.shrink();
      final current = ab.currentName.value;
      return Padding(
        padding: const EdgeInsets.only(right: 12),
        child: SizedBox(
          width: 150,
          child: DropdownButton<String>(
            isExpanded: true,
            value: names.contains(current) ? current : null,
            underline: const SizedBox.shrink(),
            borderRadius: BorderRadius.circular(8),
            items: names
                .map((n) => DropdownMenuItem<String>(
                      value: n,
                      child: Text(ab.translatedName(n),
                          overflow: TextOverflow.ellipsis),
                    ))
                .toList(),
            onChanged: (v) {
              if (v != null) ab.setCurrentName(v);
            },
          ),
        ),
      );
    });
  }

  Widget _buildUserMenu(BuildContext context, {bool compact = false}) {
    return Obx(() {
      final name = gFFI.userModel.displayNameOrUserName;
      final initial = name.isEmpty
          ? '?'
          : String.fromCharCode(name.runes.first).toUpperCase();
      return PopupMenuButton<String>(
        tooltip: '账号',
        offset: const Offset(0, 44),
        shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(10)),
        onSelected: (v) {
          if (v == 'settings') {
            DesktopTabPage.onAddSetting();
          } else if (v == 'logout') {
            logOutConfirmDialog();
          }
        },
        itemBuilder: (context) => [
          PopupMenuItem<String>(
            enabled: false,
            child: Text(gFFI.userModel.accountLabelWithHandle,
                style: TextStyle(color: ZhidieColors.subText(context))),
          ),
          const PopupMenuDivider(),
          if (!bind.isDisableSettings())
            const PopupMenuItem<String>(
              value: 'settings',
              child: Row(children: [
                Icon(Icons.settings_outlined, size: 18),
                SizedBox(width: 10),
                Text('设置'),
              ]),
            ),
          const PopupMenuItem<String>(
            value: 'logout',
            child: Row(children: [
              Icon(Icons.logout, size: 18),
              SizedBox(width: 10),
              Text('退出登录'),
            ]),
          ),
        ],
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 4),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Container(
                width: 30,
                height: 30,
                alignment: Alignment.center,
                decoration: const BoxDecoration(
                  shape: BoxShape.circle,
                  gradient: ZhidieColors.brandGradient,
                ),
                child: Text(initial,
                    style: const TextStyle(
                        color: Colors.white, fontWeight: FontWeight.w600)),
              ),
              if (!compact) ...[
                const SizedBox(width: 8),
                ConstrainedBox(
                  constraints: const BoxConstraints(maxWidth: 140),
                  child: Text(
                    name,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(color: ZhidieColors.text(context)),
                  ),
                ),
              ],
              Icon(Icons.arrow_drop_down, color: ZhidieColors.subText(context)),
            ],
          ),
        ),
      );
    });
  }

  Widget _buildBody(BuildContext context) {
    return Obx(() {
      final userModel = gFFI.userModel;
      final ab = gFFI.abModel;
      final networkError = userModel.networkError.value;
      final loading = ab.currentAbLoading.value;
      final pullError = ab.abPullError.value;
      final peers = ab.currentAbPeers.toList();
      final search = _searchText.value.trim().toLowerCase();
      _onlineVersion.value;
      _onPeersChanged(peers);

      if (networkError.isNotEmpty && peers.isEmpty) {
        return _buildContent(
          context,
          0,
          _buildMessage(
            context,
            icon: Icons.cloud_off_outlined,
            title: userModel.networkErrorFromServer.value
                ? '服务器返回错误'
                : '无法连接服务器，请检查网络',
            detail: networkError,
            action: _refresh,
          ),
        );
      }
      if (peers.isEmpty) {
        if (loading || (!ab.current.initialized && pullError.isEmpty)) {
          return _buildContent(context, 0,
              const Center(child: CircularProgressIndicator()));
        }
        if (pullError.isNotEmpty) {
          return _buildContent(
            context,
            0,
            _buildMessage(
              context,
              icon: Icons.error_outline,
              title: '云电脑列表加载失败',
              detail: pullError,
              action: _refresh,
            ),
          );
        }
        return _buildContent(
          context,
          0,
          _buildMessage(
            context,
            icon: Icons.computer_outlined,
            title: '暂无可用的云电脑，请联系客服',
            action: _refresh,
          ),
        );
      }

      final now = DateTime.now();
      final items = peers
          .where((p) => search.isEmpty || _matches(p, search))
          .map((p) => _CloudPcItem(p, parseZhidieExpiry(p.tags, now: now),
              _isOnline(p.id)))
          .toList();
      items.sort(_compareItems);

      return _buildContent(
        context,
        items.length,
        items.isEmpty
            ? _buildMessage(context,
                icon: Icons.search_off, title: '没有找到匹配的云电脑')
            : SingleChildScrollView(
                padding: const EdgeInsets.all(24),
                child: LayoutBuilder(builder: (context, constraints) {
                  final width = constraints.maxWidth < 300
                      ? constraints.maxWidth
                      : 300.0;
                  return Wrap(
                    spacing: 16,
                    runSpacing: 16,
                    children: [
                      for (final item in items)
                        SizedBox(
                          key: ValueKey(item.peer.id),
                          width: width,
                          child: _CloudPcCard(item: item),
                        ),
                      SizedBox(width: width, child: const _MoreCloudPcsTile()),
                    ],
                  );
                }),
              ),
        banner: networkError.isNotEmpty || pullError.isNotEmpty
            ? _buildBanner(context,
                networkError.isNotEmpty ? '无法连接服务器，列表可能不是最新' : pullError)
            : null,
      );
    });
  }

  Widget _buildContent(BuildContext context, int count, Widget child,
      {Widget? banner}) {
    final accent = ZhidieColors.accent(context);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        if (banner != null) banner,
        Padding(
          padding: const EdgeInsets.fromLTRB(24, 24, 24, 0),
          child: Row(
            children: [
              Text('我的云电脑',
                  style: TextStyle(
                    fontSize: 18,
                    fontWeight: FontWeight.w600,
                    color: ZhidieColors.text(context),
                  )),
              const SizedBox(width: 10),
              Container(
                padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 3),
                decoration: BoxDecoration(
                  color: accent.withOpacity(0.1),
                  borderRadius: BorderRadius.circular(20),
                ),
                child: Text('$count 台',
                    style: TextStyle(fontSize: 12, color: accent)),
              ),
            ],
          ),
        ),
        Expanded(child: child),
      ],
    );
  }

  bool _matches(Peer p, String search) {
    return p.id.toLowerCase().contains(search) ||
        p.alias.toLowerCase().contains(search) ||
        p.hostname.toLowerCase().contains(search) ||
        p.username.toLowerCase().contains(search) ||
        p.note.toLowerCase().contains(search);
  }

  int _compareItems(_CloudPcItem a, _CloudPcItem b) {
    if (a.expiry.isExpired != b.expiry.isExpired) {
      return a.expiry.isExpired ? 1 : -1;
    }
    final ao = a.online == true;
    final bo = b.online == true;
    if (ao != bo) return ao ? -1 : 1;
    return a.name.toLowerCase().compareTo(b.name.toLowerCase());
  }

  Widget _buildBanner(BuildContext context, String text) {
    return Container(
      margin: const EdgeInsets.fromLTRB(24, 16, 24, 0),
      padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
      decoration: BoxDecoration(
        color: ZhidieColors.orange.withOpacity(0.12),
        borderRadius: BorderRadius.circular(10),
      ),
      child: Row(
        children: [
          const Icon(Icons.info_outline, size: 18, color: ZhidieColors.orange),
          const SizedBox(width: 8),
          Expanded(
            child: Text(text,
                maxLines: 2,
                overflow: TextOverflow.ellipsis,
                style: TextStyle(color: ZhidieColors.text(context))),
          ),
          TextButton(onPressed: _refresh, child: const Text('重试')),
        ],
      ),
    );
  }

  Widget _buildMessage(BuildContext context,
      {required IconData icon,
      required String title,
      String? detail,
      VoidCallback? action}) {
    return Center(
      child: SingleChildScrollView(
        padding: const EdgeInsets.all(24),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            Container(
              width: 84,
              height: 84,
              alignment: Alignment.center,
              decoration: BoxDecoration(
                color: ZhidieColors.accent(context).withOpacity(0.1),
                shape: BoxShape.circle,
              ),
              child: Icon(icon, size: 40, color: ZhidieColors.accent(context)),
            ),
            const SizedBox(height: 18),
            Text(title,
                textAlign: TextAlign.center,
                style: TextStyle(
                    fontSize: 16,
                    fontWeight: FontWeight.w500,
                    color: ZhidieColors.text(context))),
            if (detail != null && detail.isNotEmpty) ...[
              const SizedBox(height: 8),
              ConstrainedBox(
                constraints: const BoxConstraints(maxWidth: 480),
                child: SelectableText(detail,
                    textAlign: TextAlign.center,
                    style: TextStyle(
                        fontSize: 12, color: ZhidieColors.subText(context))),
              ),
            ],
            if (action != null) ...[
              const SizedBox(height: 18),
              OutlinedButton.icon(
                onPressed: action,
                icon: const Icon(Icons.refresh, size: 18),
                label: const Text('刷新'),
              ),
            ],
          ],
        ),
      ),
    );
  }
}

class _HeaderShadowClipper extends CustomClipper<Rect> {
  const _HeaderShadowClipper();

  @override
  Rect getClip(Size size) => Rect.fromLTWH(0, 0, size.width, size.height + 24);

  @override
  bool shouldReclip(_HeaderShadowClipper oldClipper) => false;
}

class _CloudPcItem {
  final Peer peer;
  final ZhidieExpiry expiry;
  final bool? online;

  _CloudPcItem(this.peer, this.expiry, this.online);

  String get name {
    if (peer.alias.trim().isNotEmpty) return peer.alias.trim();
    if (peer.hostname.trim().isNotEmpty) return peer.hostname.trim();
    return formatID(peer.id);
  }
}

class _CloudPcCard extends StatefulWidget {
  final _CloudPcItem item;
  const _CloudPcCard({Key? key, required this.item}) : super(key: key);

  @override
  State<_CloudPcCard> createState() => _CloudPcCardState();
}

class _CloudPcCardState extends State<_CloudPcCard> {
  bool _hover = false;

  _CloudPcItem get item => widget.item;
  bool get _expired => item.expiry.isExpired;

  void _connect() {
    if (_expired) return;
    connectInPeerTab(context, item.peer, PeerTabIndex.ab);
  }

  Future<void> _connectWithPassword() async {
    if (_expired) return;
    final password = await showDialog<String>(
      context: context,
      builder: (_) => _PasswordConnectDialog(name: item.name),
    );
    if (!mounted || _expired || password == null || password.isEmpty) return;
    final peer = item.peer;
    if (peer.alias.isNotEmpty &&
        (await bind.mainGetPeerOption(id: peer.id, key: 'alias')).isEmpty) {
      await bind.mainSetPeerAlias(id: peer.id, alias: peer.alias);
    }
    if (!mounted || _expired) return;
    connect(context, peer.id, password: password, isSharedPassword: false);
  }

  @override
  Widget build(BuildContext context) {
    final accent = ZhidieColors.accent(context);
    final dark = ZhidieColors.isDark(context);
    final borderColor = _hover
        ? accent.withOpacity(0.3)
        : (dark ? Colors.white10 : const Color(0xFFE3E8F0));
    final card = AnimatedContainer(
      duration: const Duration(milliseconds: 150),
      height: _kCloudPcCardHeight,
      padding: const EdgeInsets.all(16),
      decoration: BoxDecoration(
        color: ZhidieColors.card(context),
        borderRadius: BorderRadius.circular(12),
        border: Border.all(color: borderColor),
        boxShadow: _hover
            ? [
                BoxShadow(
                  color: accent.withOpacity(dark ? 0.35 : 0.18),
                  blurRadius: 18,
                  offset: const Offset(0, 6),
                )
              ]
            : ZhidieColors.cardShadow(context),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              _buildPlatformIcon(),
              const SizedBox(width: 12),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      item.name,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        fontSize: 15,
                        fontWeight: FontWeight.w600,
                        color: ZhidieColors.text(context),
                      ),
                    ),
                    const SizedBox(height: 3),
                    Text(
                      'ID ${formatID(item.peer.id)}',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                          fontSize: 12, color: ZhidieColors.subText(context)),
                    ),
                  ],
                ),
              ),
              PopupMenuButton<String>(
                tooltip: '更多操作',
                enabled: !_expired,
                onSelected: (value) {
                  if (value == 'password') _connectWithPassword();
                },
                itemBuilder: (_) => const [
                  PopupMenuItem<String>(
                    value: 'password',
                    child: Text('输入密码连接'),
                  ),
                ],
                icon: const Icon(Icons.more_horiz, size: 20),
              ),
            ],
          ),
          const Spacer(),
          Row(
            children: [
              _buildStatus(context),
              const SizedBox(width: 12),
              Expanded(child: _buildExpiry(context)),
            ],
          ),
          const SizedBox(height: 16),
          SizedBox(
            width: double.infinity,
            height: 36,
            child: ElevatedButton(
              onPressed: _expired ? null : _connect,
              style: ElevatedButton.styleFrom(
                foregroundColor: Colors.white,
                elevation: 0,
                shape: RoundedRectangleBorder(
                    borderRadius: BorderRadius.circular(10)),
              ),
              child: Text(_expired ? '不可用' : '连接'),
            ),
          ),
        ],
      ),
    );
    return MouseRegion(
      onEnter: (_) => setState(() => _hover = true),
      onExit: (_) => setState(() => _hover = false),
      child: GestureDetector(
        onDoubleTap: _expired ? null : _connect,
        child: Opacity(opacity: _expired ? 0.6 : 1.0, child: card),
      ),
    );
  }

  Widget _buildPlatformIcon() {
    final platform = item.peer.platform;
    return Container(
      width: 44,
      height: 44,
      alignment: Alignment.center,
      decoration: BoxDecoration(
        gradient: _expired
            ? const LinearGradient(colors: [Colors.grey, Colors.blueGrey])
            : ZhidieColors.brandGradient,
        borderRadius: BorderRadius.circular(10),
      ),
      child: platform.isEmpty
          ? const Icon(Icons.desktop_windows_outlined,
              color: Colors.white, size: 22)
          : getPlatformImage(platform, size: 22),
    );
  }

  Widget _buildStatus(BuildContext context) {
    final online = item.online;
    final Color color;
    final String text;
    if (online == true) {
      color = ZhidieColors.online;
      text = '在线';
    } else if (online == false) {
      color = ZhidieColors.offline;
      text = '离线';
    } else {
      color = ZhidieColors.offline.withOpacity(0.5);
      text = '检测中';
    }
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 4),
      decoration: BoxDecoration(
        color: color.withOpacity(0.12),
        borderRadius: BorderRadius.circular(20),
      ),
      child: Text(text,
          style: TextStyle(
              fontSize: 12,
              fontWeight: FontWeight.w500,
              color: online == true
                  ? ZhidieColors.isDark(context)
                      ? ZhidieColors.tealLight
                      : const Color(0xFF23804F)
                  : ZhidieColors.subText(context))),
    );
  }

  Widget _buildExpiry(BuildContext context) {
    final expiry = item.expiry;
    String? text;
    Color color = ZhidieColors.subText(context);
    if (expiry.isExpired) {
      text = '已到期，请联系客服续费';
      color = Theme.of(context).colorScheme.error;
    } else if (expiry.dateText != null) {
      text = '到期 ${expiry.dateText}';
      if (expiry.isExpiringSoon) color = ZhidieColors.orange;
    }
    if (text == null) return const SizedBox.shrink();
    return Row(
      children: [
        Icon(Icons.calendar_today_outlined, size: 14, color: color),
        const SizedBox(width: 6),
        Expanded(
          child: Text(
            text,
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
            style: TextStyle(
              fontSize: 12,
              color: color,
              fontWeight: expiry.isExpiringSoon || expiry.isExpired
                  ? FontWeight.w600
                  : null,
            ),
          ),
        ),
      ],
    );
  }
}

class _MoreCloudPcsTile extends StatelessWidget {
  const _MoreCloudPcsTile();

  @override
  Widget build(BuildContext context) {
    final accent = ZhidieColors.accent(context);
    return CustomPaint(
      foregroundPainter: _DashedCardBorder(accent.withOpacity(0.3)),
      child: Container(
        height: _kCloudPcCardHeight,
        alignment: Alignment.center,
        padding: const EdgeInsets.all(24),
        decoration: BoxDecoration(
          color: accent.withOpacity(0.03),
          borderRadius: BorderRadius.circular(12),
        ),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            Container(
              width: 48,
              height: 48,
              decoration: BoxDecoration(
                color: accent.withOpacity(0.1),
                shape: BoxShape.circle,
              ),
              child: Icon(Icons.headset_mic_outlined, color: accent, size: 24),
            ),
            const SizedBox(height: 14),
            Text('需要更多云电脑？',
                style: TextStyle(
                    fontSize: 15,
                    fontWeight: FontWeight.w600,
                    color: ZhidieColors.text(context))),
            const SizedBox(height: 6),
            Text('请联系客服开通',
                style: TextStyle(
                    fontSize: 12, color: ZhidieColors.subText(context))),
          ],
        ),
      ),
    );
  }
}

class _DashedCardBorder extends CustomPainter {
  final Color color;
  const _DashedCardBorder(this.color);

  @override
  void paint(Canvas canvas, Size size) {
    final path = Path()
      ..addRRect(RRect.fromRectAndRadius(
          (Offset.zero & size).deflate(0.5), const Radius.circular(12)));
    final paint = Paint()
      ..color = color
      ..style = PaintingStyle.stroke
      ..strokeWidth = 1;
    for (final metric in path.computeMetrics()) {
      for (double offset = 0; offset < metric.length; offset += 10) {
        canvas.drawPath(metric.extractPath(offset, offset + 5), paint);
      }
    }
  }

  @override
  bool shouldRepaint(_DashedCardBorder oldDelegate) =>
      oldDelegate.color != color;
}

class _PasswordConnectDialog extends StatefulWidget {
  final String name;
  const _PasswordConnectDialog({required this.name});

  @override
  State<_PasswordConnectDialog> createState() => _PasswordConnectDialogState();
}

class _PasswordConnectDialogState extends State<_PasswordConnectDialog> {
  final _password = TextEditingController();
  bool _obscure = true;

  @override
  void dispose() {
    _password.dispose();
    super.dispose();
  }

  void _submit() {
    if (_password.text.isNotEmpty) Navigator.of(context).pop(_password.text);
  }

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      scrollable: true,
      title: const Text('输入密码连接'),
      content: SizedBox(
        width: 320,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Text(widget.name, style: Theme.of(context).textTheme.bodySmall),
            const SizedBox(height: 16),
            TextField(
              controller: _password,
              autofocus: true,
              obscureText: _obscure,
              onChanged: (_) => setState(() {}),
              onSubmitted: (_) => _submit(),
              decoration: InputDecoration(
                labelText: '密码',
                suffixIcon: IconButton(
                  tooltip: _obscure ? '显示密码' : '隐藏密码',
                  onPressed: () => setState(() => _obscure = !_obscure),
                  icon: Icon(_obscure
                      ? Icons.visibility_off_outlined
                      : Icons.visibility_outlined),
                ),
              ),
            ),
          ],
        ),
      ),
      actions: [
        OutlinedButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('取消'),
        ),
        FilledButton(
          onPressed: _password.text.isEmpty ? null : _submit,
          child: const Text('连接'),
        ),
      ],
    );
  }
}

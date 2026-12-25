import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:get/get.dart';

import '../common.dart';
import '../common/formatter/id_formatter.dart';
import '../common/widgets/login.dart';
import '../common/widgets/peer_card.dart' show connectInPeerTab;
import '../desktop/pages/desktop_tab_page.dart';
import '../desktop/pages/desktop_home_page.dart' show setPasswordDialog;
import '../models/ab_model.dart';
import '../models/peer_model.dart';
import '../models/peer_tab_model.dart' show PeerTabIndex;
import '../models/platform_model.dart';
import 'zhidie_platform.dart';
import 'zhidie_account_password.dart';
import 'zhidie_addon_intro.dart';
import 'zhidie_api.dart';
import 'zhidie_contact.dart';
import 'zhidie_servers.dart';
import 'zhidie_error.dart';
import 'zhidie_expiry.dart';
import 'zhidie_install.dart';
import 'zhidie_host_page.dart';
import 'zhidie_shell.dart';
import 'zhidie_lan.dart';
import 'zhidie_agent_link.dart';
import 'zhidie_privacy_panel.dart';
import 'zhidie_staff_cleanup.dart';
import 'zhidie_theme.dart';
import 'zhidie_dialog_style.dart';
import 'zhidie_glass.dart';
import 'zhidie_login_page.dart';
import 'zhidie_assistance_page.dart';
import 'zhidie_connect_link.dart';
import 'zhidie_connect_prompts.dart';
import 'zhidie_connection_diagnostics.dart';
import 'zhidie_update.dart';

const _kQueryOnlinesEvent = 'callback_query_onlines';
const _kOnlineHandlerName = 'zhidie cloud pc';
const _kQueryOnlinesInterval = Duration(seconds: 6);

bool zhidieHandleConnectLink({List<String>? cmdArgs, Uri? uri, String? uriString}) {
  final link = cmdArgs != null && cmdArgs.isNotEmpty
      ? Uri.tryParse(cmdArgs.first)
      : uri ?? (uriString == null ? null : Uri.tryParse(uriString));
  if (link == null || !zhidieIsConnectLink(link)) return false;
  if (!zhidieDesktopClient || isWeb || bind.isIncomingOnly()) return false;
  // Cold-start handling hides the main window after handleUriLink returns.
  unawaited(Future<void>.delayed(Duration.zero, () => _openConnectLink(link)));
  return true;
}

Future<void> _openConnectLink(Uri link) async {
  await zhidieShowConnectLinkWindow(() => windowOnTop(null));
  final context = globalKey.currentContext;
  if (context == null) return;
  final target = zhidieConnectTarget(link);
  if (target == null) {
    showToast('知迭连接链接无效，请回到打开它的页面刷新后重试');
    return;
  }
  final id = target.id;
  final isLoggedIn = gFFI.userModel.isLogin;
  final ab = gFFI.abModel;
  final token = isLoggedIn ? getHttpHeaders()['Authorization'] : null;
  await zhidieOpenConnectDevice<Peer>(id,
      isLoggedIn: isLoggedIn,
      findDevice: ab.find,
      refreshAddressBook: ab.refreshForDeviceLookup,
      isCurrentAccount: () =>
          context.mounted && getHttpHeaders()['Authorization'] == token,
      // Without a slot this is the list's own 连接 button: no linkRef, so the same grant request.
      connectDevice: (peer) => _connectCloudPc(
          context, _CloudPcItem(peer, parseZhidieExpiry(peer.tags)),
          linkRef: target.ref),
      notify: showToast,
      ownCloudPc: target.ref == null,
      isExpired: (peer) => parseZhidieExpiry(peer.tags).isExpired);
}

/// Customer shell, with account features available after login.
class ZhidieCloudPcPage extends StatefulWidget {
  final bool generalRemote;
  const ZhidieCloudPcPage({Key? key, this.generalRemote = false}) : super(key: key);

  @override
  State<ZhidieCloudPcPage> createState() => _ZhidieCloudPcPageState();
}

class _ZhidieCloudPcPageState extends State<ZhidieCloudPcPage> {
  final TextEditingController _search = TextEditingController();
  final RxString _searchText = ''.obs;
  final _online = <String, ValueNotifier<bool?>>{};
  final _onlineOrder = ValueNotifier(0);
  List<_CloudPcItem> _timedItems = [];
  Set<String> _lastQueried = {};
  List<String> _currentIds = [];
  Timer? _timer;
  AppLifecycleListener? _lanLifecycle;
  Timer? _lanRetry;
  Worker? _loginWorker;
  Worker? _addonWorker;
  String? _selectedId;
  _CloudView _view = _CloudView.detail;
  bool _showMoreInfo = true;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted && gFFI.userModel.isLogin) {
        unawaited(zhidieCheckPasswordChange(context));
      }
    });
    ZhidieAddons.state.addListener(_onAddons);
    unawaited(ZhidieAddons.refresh());
    _addonWorker = ever<String>(gFFI.userModel.userName,
        (_) => unawaited(ZhidieAddons.refresh()));
    if (zhidieDesktopClient && widget.generalRemote) {
      platformFFI.registerEventHandler(kZhidieShowLogin, 'zhidie login', (_) async {
        if (mounted) setState(() => _view = _CloudView.login);
      }, replace: true);
      platformFFI.registerEventHandler(
          zhidiePasswordChangeRequiredCode, 'zhidie account', (_) async {
        if (mounted && await zhidieCheckPasswordChange(context)) {
          await windowOnTop(null);
        }
      }, replace: true);
    }
    if (widget.generalRemote) {
      _view = _CloudView.assistance;
      if (zhidieLanSupported) {
        final reconcileLan = zhidieMacClient
            ? zhidieStopLoggedOutCustomerLan : zhidieRejoinWindowsLan;
        _lanLifecycle = AppLifecycleListener(onResume: reconcileLan);
        _lanRetry = Timer.periodic(const Duration(seconds: 15),
            (_) => unawaited(reconcileLan()));
      }
      zhidieStopLoggedOutCustomerLan();
      _loginWorker = ever<String>(gFFI.userModel.userName, (_) {
        zhidieStopLoggedOutCustomerLan();
        _timer?.cancel();
        _timer = gFFI.userModel.isLogin
            ? Timer.periodic(_kQueryOnlinesInterval, (_) => _queryOnlines())
            : null;
        if (!gFFI.userModel.isLogin) {
          _currentIds = [];
          _lastQueried = {};
          _timedItems = [];
          for (final status in _online.values) {
            status.dispose();
          }
          _online.clear();
          _selectedId = null;
        }
        if (mounted) {
          if (zhidieDesktopClient && !gFFI.userModel.isLogin) {
            unawaited(zhidieShowLogin());
          } else {
            setState(() => _view = _CloudView.assistance);
          }
        }
      });
    }
    platformFFI.registerEventHandler(
        _kQueryOnlinesEvent, _kOnlineHandlerName, _onQueryOnlines,
        replace: true);
    if (!widget.generalRemote || gFFI.userModel.isLogin) {
      _timer = Timer.periodic(_kQueryOnlinesInterval, (_) => _queryOnlines());
    }
  }

  void _onAddons() {
    if (!mounted) return;
    setState(() {
      // Opened while the intro was showing: go straight to the real LAN page.
      if (_view == _CloudView.lanIntro && ZhidieAddons.state.value.known &&
          ZhidieAddons.state.value.allows(ZhidieAddon.lan)) {
        _view = _CloudView.detail;
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted) {
            showDialog<void>(context: context, builder: (_) => const ZhidieLanDialog());
          }
        });
      }
    });
  }

  @override
  void dispose() {
    _timer?.cancel();
    _lanLifecycle?.dispose();
    _lanRetry?.cancel();
    _loginWorker?.dispose();
    _addonWorker?.dispose();
    ZhidieAddons.state.removeListener(_onAddons);
    if (zhidieDesktopClient && widget.generalRemote) {
      platformFFI.unregisterEventHandler(kZhidieShowLogin, 'zhidie login');
      platformFFI.unregisterEventHandler(
          zhidiePasswordChangeRequiredCode, 'zhidie account');
    }
    platformFFI.unregisterEventHandler(
        _kQueryOnlinesEvent, _kOnlineHandlerName);
    for (final status in _online.values) {
      status.dispose();
    }
    _onlineOrder.dispose();
    _search.dispose();
    super.dispose();
  }

  Future<void> _onQueryOnlines(Map<String, dynamic> evt) async {
    if (!mounted) return;
    final updates = <String, bool>{
      for (final id in (evt['onlines'] ?? '').toString().split(',')) id: true,
      for (final id in (evt['offlines'] ?? '').toString().split(',')) id: false,
    };
    var reorder = false;
    for (final entry in updates.entries) {
      if (entry.key.isEmpty || !_lastQueried.contains(entry.key)) continue;
      final status = _onlineStatus(entry.key);
      if (status.value == entry.value) continue;
      reorder |= (status.value == true) != entry.value;
      status.value = entry.value;
    }
    if (reorder && _lastQueried.length > 1) _onlineOrder.value++;
  }

  void _queryOnlines() {
    if (!mounted || (widget.generalRemote && !gFFI.userModel.isLogin) ||
        _currentIds.isEmpty) return;
    final now = DateTime.now();
    if (_timedItems.any((item) =>
        parseZhidieExpiry(item.peer.tags, now: now).state != item.expiry.state)) {
      setState(() {});
    }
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
    if (widget.generalRemote && !gFFI.userModel.isLogin) return;
    if (gFFI.userModel.networkError.isNotEmpty) {
      gFFI.userModel.refreshCurrentUser();
    } else {
      gFFI.abModel.pullAb(force: ForcePullAb.listAndCurrent, quiet: false);
    }
    _queryOnlines();
  }

  ValueNotifier<bool?> _onlineStatus(String id) =>
      _online.putIfAbsent(id, () => ValueNotifier(null));

  List<_CloudPcItem> _orderedItems(List<_CloudPcItem> items) => [
    for (final expired in [false, true])
      for (final online in [true, false])
        for (final item in items)
          if (item.expiry.isExpired == expired &&
              (_onlineStatus(item.peer.id).value == true) == online) item,
  ];

  Widget _withOnlineOrder(List<_CloudPcItem> items,
      Widget Function(List<_CloudPcItem>) builder) => ValueListenableBuilder<int>(
        valueListenable: _onlineOrder,
        builder: (_, __, ___) => builder(_orderedItems(items)),
      );

  @override
  Widget build(BuildContext context) => Obx(() {
        if (widget.generalRemote && !gFFI.userModel.isLogin) {
          return ZhidieShell(
            sidebar: _buildSidebar(context, []),
            child: _buildRemotePanel(),
          );
        }
        final ab = gFFI.abModel;
        final peers = ab.currentAbPeers.toList();
        String listMessage(String error) => error.isEmpty ? '' : zhidieError(error,
            fallback: '云电脑列表加载失败，请检查网络后点刷新');
        final networkError = listMessage(gFFI.userModel.networkError.value);
        final pullError = listMessage(ab.abPullError.value);
        final loading = ab.currentAbLoading.value;
        final initialized = ab.current.initialized;
        _onPeersChanged(peers);
        final now = DateTime.now();
        final items = peers.map((p) => _CloudPcItem(
            p, parseZhidieExpiry(p.tags, now: now))).toList()
          ..sort(_compareItems);
        _timedItems = items.where((item) =>
            item.expiry.state != ZhidieExpiryState.none).toList();
        final labels = zhidieDistinctNames(
            [for (final item in items) (name: item.name, id: item.peer.id)]);
        for (var i = 0; i < items.length; i++) {
          items[i].label = labels[i];
        }
        final selected = items.where((item) => item.peer.id == _selectedId).firstOrNull;
        final showAgent = zhidieAgentEnabled &&
            (!zhidieAgentOnMac || items.any((item) => item.canUseAgent));
        final hasAddressBookChoice = ab.addressbooks.length > 1;
        final details = <String, Widget>{};
        Widget content(_CloudPcItem? selected) => SingleChildScrollView(
            key: ValueKey(_view == _CloudView.detail
                ? 'detail-${selected?.peer.id}' : _view.name),
            padding: macStyle(context) == null
                ? const EdgeInsets.symmetric(horizontal: 26, vertical: 22)
                : ZhidieMacStyle.pageInsets,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                if (hasAddressBookChoice) ...[
                  _buildAbSelector(),
                  const SizedBox(height: 12),
                ],
                if (!bind.mainIsInstalled() && !bind.isDisableInstallation()) ...[
                  const ZhidieInstallBanner(),
                  const SizedBox(height: 14),
                ],
                if (networkError.isNotEmpty || pullError.isNotEmpty) ...[
                  _buildBanner(context, networkError.isNotEmpty
                      ? '无法连接服务器，列表可能不是最新' : pullError),
                  const SizedBox(height: 14),
                ],
                if (_view == _CloudView.host) ...[
                  Align(alignment: Alignment.centerRight,
                      child: _buildRefresh(context, loading)),
                  ZhidieLocalHostPage(
                    embedded: true,
                    onCustomerLogin: () => setState(() => _view = _CloudView.detail),
                    onManagePassword: setPasswordDialog,
                  ),
                ]
                else if (_view == _CloudView.lanIntro)
                  const ZhidieAddonIntro(addon: ZhidieAddon.lan)
                else if (showAgent && _view == _CloudView.agent &&
                    !ZhidieAddons.state.value.allows(ZhidieAddon.agent))
                  const ZhidieAddonIntro(addon: ZhidieAddon.agent)
                else if (showAgent && _view == _CloudView.agent)
                  _withOnlineOrder(items, (ordered) => ZhidieAgentLink(
                    key: ValueKey(gFFI.userModel.userName.value), devices: [
                    for (final item in ordered)
                      if (item.canUseAgent)
                        (item.peer.id, item.label),
                  ]))
                else if (_view == _CloudView.servers &&
                    !ZhidieAddons.state.value.allows(ZhidieAddon.servers))
                  const ZhidieAddonIntro(addon: ZhidieAddon.servers)
                else if (_view == _CloudView.servers)
                  _serversPanel(items)
                else if (_view == _CloudView.privacy && !ZhidieAddons.hasCurrentRole)
                  Text('正在加载账号信息…',
                      style: TextStyle(fontSize: 13, color: ZhidieColors.caption(context)))
                else if (_view == _CloudView.privacy)
                  ZhidieAddons.state.value.staff
                      // Staff clean up after the lease; a leased cloud PC is still the customer's.
                      ? _withOnlineOrder(items, (ordered) {
                          final ended = [
                            for (final item in ordered)
                              if (!item.leased && item.peer.platform.toLowerCase() == 'windows')
                                item,
                          ];
                          return ZhidieStaffCleanupList(
                            devices: [for (final item in ended) (item.peer.id, item.label)],
                            expiredIds: {
                              for (final item in ended) if (item.expiry.isExpired) item.peer.id
                            },
                            onConnect: (id) => _connect(
                                ended.firstWhere((item) => item.peer.id == id)),
                          );
                        })
                      : _withOnlineOrder(items, (ordered) => ZhidiePrivacyPanel(devices: [
                    for (final item in ordered)
                      if (!item.expiry.isExpired && item.peer.platform.toLowerCase() == 'windows')
                        (item.peer.id, item.label),
                  ]))
                else if (_view == _CloudView.all)
                  _buildAll(context, items, loading: loading,
                      emptyState: items.isEmpty ? _buildEmptyState(context,
                          networkError, pullError, loading, initialized) : null)
                else if (selected != null)
                  _buildDetail(context, selected, loading)
                else ...[
                  Align(alignment: Alignment.centerRight,
                      child: _buildRefresh(context, loading)),
                  _buildEmptyState(context, networkError, pullError,
                      loading, initialized),
                ],
              ],
            ),
          );
        return ZhidieShell(
          sidebar: _buildSidebar(context, items, showAgent: showAgent),
          child: widget.generalRemote &&
              (_view == _CloudView.assistance || _view == _CloudView.recent ||
                  _view == _CloudView.login)
              ? _buildRemotePanel()
              : _view == _CloudView.detail && selected == null && items.isNotEmpty
                  ? _withOnlineOrder(items, (ordered) => details.putIfAbsent(
                      ordered.first.peer.id, () => content(ordered.first)))
                  : content(selected ?? items.firstOrNull),
        );
      });

  Widget _serversPanel(List<_CloudPcItem> items) {
    final devices = items.where((item) => !item.expiry.isExpired &&
        item.peer.platform.toLowerCase() == 'windows').toList();
    return ListenableBuilder(
      listenable: Listenable.merge([
        for (final item in devices) _onlineStatus(item.peer.id),
      ]),
      builder: (_, __) => ZhidieServersPanel(
        key: ValueKey(gFFI.userModel.userName.value),
        devices: [
          for (final item in _orderedItems(devices))
            (item.peer.id, item.label, _onlineStatus(item.peer.id).value),
        ],
      ),
    );
  }

  Widget _buildRemotePanel() {
    if (_view == _CloudView.login && !gFFI.userModel.isLogin) {
      return const ZhidieLoginPage(embedded: true);
    }
    return ZhidieAssistancePage(recentOnly: _view == _CloudView.recent);
  }

  Widget _buildSidebar(BuildContext context, List<_CloudPcItem> items, {bool showAgent = false}) {
    final dark = ZhidieColors.isDark(context);
    final rows = <(String, bool), Widget>{};
    final mac = macStyle(context);
    Widget group(String text) => Padding(
          padding: const EdgeInsets.fromLTRB(10, 10, 10, 4),
          child: Text(text, style: TextStyle(
              fontSize: 12, height: 1.25, fontWeight: FontWeight.w500,
              color: mac?.secondary ?? (dark ? ZhidieColors.darkMuted : ZhidieColors.caption(context)))),
        );
    final addons = ZhidieAddons.state.value;
    Widget addonTag() => Text('增值', style: TextStyle(fontSize: 11,
        fontWeight: FontWeight.w600,
        color: dark ? ZhidieColors.darkAccent : ZhidieColors.warningText(context)));
    Widget tool(IconData icon, String text, VoidCallback onTap,
            {bool selected = false}) => ZhidieSidebarRow(
          leading: Icon(icon, size: 20, color: ZhidieColors.accent(context)),
          label: text, onTap: onTap, selected: selected,
        );
    return Padding(
      padding: const EdgeInsets.fromLTRB(12, 4, 12, 12),
      child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
        Expanded(
          child: _withOnlineOrder(items, (ordered) {
            final selected = ordered.any((item) => item.peer.id == _selectedId)
                ? _selectedId : ordered.firstOrNull?.peer.id;
            final staff = ZhidieAddons.state.value.staff;
            final pcs = staff ? [...ordered.where((item) => item.leased),
                ...ordered.where((item) => !item.leased)] : ordered;
            return ListView(padding: EdgeInsets.zero, children: [
            if (widget.generalRemote) ...[
              tool(Icons.swap_horiz, '远程协助',
                  () => setState(() => _view = _CloudView.assistance),
                  selected: _view == _CloudView.assistance),
              tool(Icons.history, '最近连接',
                  () => setState(() => _view = _CloudView.recent),
                  selected: _view == _CloudView.recent),
            ],
            if (!widget.generalRemote || gFFI.userModel.isLogin) ...[
            if (!staff) group('我的云电脑'),
            for (final (i, item) in pcs.indexed) ...[
              if (staff && (i == 0 || pcs[i - 1].leased != item.leased))
                group(item.leased ? '租期内' : '不在租期内'),
              rows.putIfAbsent(
                (item.peer.id, _view == _CloudView.detail && selected == item.peer.id),
                () => ZhidieSidebarRow(
                  key: ValueKey(item.peer.id),
                  leading: _platformIcon(item, 22),
                  label: item.label,
                  selected: _view == _CloudView.detail && selected == item.peer.id,
                  expired: item.expiry.isExpired,
                  subtitle: mac == null || item.expiry.isExpired ? null
                      : ValueListenableBuilder<bool?>(valueListenable: _onlineStatus(item.peer.id),
                        builder: (_, online, __) => mac.deviceSubtitle(online, item.expiry)),
                  trailing: item.expiry.isExpired
                      ? Text('已到期', style: TextStyle(
                          color: ZhidieColors.dangerText(context), fontSize: 11))
                      : _statusDot(item),
                  onTap: () => _select(item),
                ),
              ),
            ],
            tool(Icons.grid_view_outlined, '全部云电脑',
                () => _openAccountView(_CloudView.all),
                selected: _view == _CloudView.all),
            group('工具'),
            ZhidieSidebarRow(
              leading: Icon(Icons.lan_outlined, size: 20,
                  color: ZhidieColors.accent(context)),
              label: '虚拟局域网',
              trailing: addons.allows(ZhidieAddon.lan) ? null : addonTag(),
              onTap: () {
                unawaited(ZhidieAddons.refresh());
                if (addons.allows(ZhidieAddon.lan) || zhidieMacLanPresent) {
                  showDialog<void>(context: context,
                      builder: (_) => const ZhidieLanDialog());
                } else {
                  setState(() => _view = _CloudView.lanIntro);
                }
              },
              selected: _view == _CloudView.lanIntro),
            if (showAgent)
            ZhidieSidebarRow(
              leading: Icon(Icons.terminal_rounded, size: 20,
                  color: ZhidieColors.accent(context)),
              label: '云端智能体',
              trailing: addons.allows(ZhidieAddon.agent)
                  ? Text('选装', style: TextStyle(fontSize: 11,
                      color: ZhidieColors.caption(context)))
                  : addonTag(),
              onTap: () {
                unawaited(ZhidieAddons.refresh());
                setState(() => _view = _CloudView.agent);
              },
              selected: _view == _CloudView.agent),
            ZhidieSidebarRow(
              leading: Icon(Icons.dns_outlined, size: 20,
                  color: ZhidieColors.accent(context)),
              label: '服务器直连',
              trailing: addons.allows(ZhidieAddon.servers) ? null : addonTag(),
              onTap: () {
                unawaited(ZhidieAddons.refresh());
                setState(() => _view = _CloudView.servers);
              },
              selected: _view == _CloudView.servers),
            if (zhidieDesktopClient && gFFI.userModel.isLogin)
              tool(Icons.privacy_tip_outlined, '密钥与隐私',
                () => _openAccountView(_CloudView.privacy),
                selected: _view == _CloudView.privacy),
            if (!widget.generalRemote)
              tool(Icons.desktop_windows_outlined, '本机被控',
                () => setState(() => _view = _CloudView.host),
                selected: _view == _CloudView.host),
            ] else if (zhidieMacLanPresent)
              tool(Icons.lan_outlined, '虚拟局域网', () => showDialog<void>(
                  context: context, builder: (_) => const ZhidieLanDialog())),
            ]);
          }),
        ),
        Divider(height: 12, indent: 10, endIndent: 10,
            color: ZhidieColors.text(context).withOpacity(.10)),
        if (widget.generalRemote && !gFFI.userModel.isLogin)
          ZhidieFrost(radius: 20, child: InkWell(
            borderRadius: BorderRadius.circular(20),
            onTap: () => setState(() => _view = _CloudView.login),
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 12),
              child: Row(children: [
                Text('登录', style: TextStyle(fontSize: 14,
                    fontWeight: FontWeight.w600, color: ZhidieColors.accent(context))),
                const SizedBox(width: 8),
                Flexible(child: Text('查看我的云电脑', style: TextStyle(fontSize: 12,
                    color: ZhidieColors.caption(context)))),
              ]),
            ),
          ))
        else
          _buildUserMenu(context),
        ZhidieUpdateSidebar(child: bind.isDisableSettings()
            ? const SizedBox.shrink()
            : tool(Icons.settings_outlined, '设置', DesktopTabPage.onAddSetting)),
      ]),
    );
  }

  Widget _buildRefresh(BuildContext context, bool loading) => IconButton(
          tooltip: '刷新',
          onPressed: loading ? null : _refresh,
          icon: loading
              ? const SizedBox(width: 16, height: 16,
                  child: CircularProgressIndicator(strokeWidth: 2))
              : Icon(Icons.refresh, size: 19,
                  color: ZhidieColors.accent(context)),
          constraints: const BoxConstraints.tightFor(width: 32, height: 32),
          padding: EdgeInsets.zero,
      );

  Widget _buildAbSelector() => Obx(() {
        final ab = gFFI.abModel;
        final names = ab.addressbooks.keys.toList();
        if (names.length <= 1) return const SizedBox.shrink();
        final current = ab.currentName.value;
        return Align(
          alignment: Alignment.centerLeft,
          child: SizedBox(width: 180, height: 32,
            child: DropdownButton<String>(
              isExpanded: true,
              value: names.contains(current) ? current : null,
              underline: const SizedBox.shrink(),
              borderRadius: BorderRadius.circular(8),
              style: Theme.of(context).textTheme.bodySmall?.copyWith(
                  color: ZhidieColors.subText(context)),
              items: names.map((name) => DropdownMenuItem<String>(
                value: name,
                child: Text(ab.translatedName(name),
                    overflow: TextOverflow.ellipsis),
              )).toList(),
              onChanged: (value) {
                if (value != null) ab.setCurrentName(value);
              },
            ),
          ),
        );
      });

  Widget _buildUserMenu(BuildContext context) => Obx(() {
        final name = gFFI.userModel.displayNameOrUserName;
        final initial = name.isEmpty ? '?' :
            String.fromCharCode(name.runes.first).toUpperCase();
        return PopupMenuButton<String>(
          tooltip: '账号',
          shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(10)),
          onSelected: (value) {
            if (value == 'settings') DesktopTabPage.onAddSetting();
            if (value == 'password') zhidieChangeAccountPassword(context);
            if (value == 'logout') logOutConfirmDialog();
          },
          itemBuilder: (_) => [
            PopupMenuItem<String>(enabled: false,
              child: Text(gFFI.userModel.accountLabelWithHandle,
                  style: TextStyle(color: ZhidieColors.subText(context)))),
            const PopupMenuDivider(),
            if (!bind.isDisableSettings())
              const PopupMenuItem<String>(value: 'settings', child: Text('设置')),
            const PopupMenuItem<String>(value: 'password', child: Text('修改密码')),
            const PopupMenuItem<String>(value: 'logout', child: Text('退出登录')),
          ],
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
            child: Row(children: [
              Container(width: 28, height: 28, alignment: Alignment.center,
                decoration: BoxDecoration(
                    shape: BoxShape.circle, gradient: ZhidieColors.gradient(context)),
                child: Text(initial, style: const TextStyle(
                    color: Colors.white, fontWeight: FontWeight.w600))),
              const SizedBox(width: 9),
              Expanded(child: Text(name, maxLines: 1,
                overflow: TextOverflow.ellipsis, style: const TextStyle(fontSize: 13))),
              Icon(Icons.keyboard_arrow_down, size: 16,
                  color: ZhidieColors.subText(context)),
            ]),
          ),
        );
      });

  void _select(_CloudPcItem item) => setState(() {
        _selectedId = item.peer.id;
        _view = _CloudView.detail;
      });

  Future<void> _connect(_CloudPcItem item,
      {bool fileTransfer = false, String? debugPassword}) =>
      _connectCloudPc(context, item,
          fileTransfer: fileTransfer, debugPassword: debugPassword);

  Future<void> _connectWithPassword(_CloudPcItem item) async {
    if (widget.generalRemote && !gFFI.userModel.isLogin) return;
    if (parseZhidieExpiry(item.peer.tags).isExpired) return;
    if (await zhidieAccountBlocksConnection() || !mounted ||
        !ZhidieAddons.state.value.staff) return;
    final password = await showDialog<String>(context: context,
        builder: (_) => _PasswordConnectDialog(name: item.name));
    if (!mounted || (widget.generalRemote && !gFFI.userModel.isLogin) ||
        password == null || password.isEmpty ||
        parseZhidieExpiry(item.peer.tags).isExpired) return;
    await _connect(item, debugPassword: password);
  }

  Widget _buildDetail(BuildContext context, _CloudPcItem item, bool loading) => Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Row(children: [
            Expanded(child: Row(children: [
              Flexible(child: Text(item.name, maxLines: 1,
                overflow: TextOverflow.ellipsis, style: Theme.of(context).textTheme.headlineSmall)),
              const SizedBox(width: 12),
              _statusPill(context, item),
            ])),
            const SizedBox(width: 12),
            _buildRefresh(context, loading),
            if (ZhidieAddons.state.value.staff) PopupMenuButton<String>(
              tooltip: '更多操作', enabled: !item.expiry.isExpired,
              onSelected: (_) => _connectWithPassword(item),
              itemBuilder: (_) => const [PopupMenuItem<String>(
                value: 'password', child: Text('使用调试密码协助'))],
              icon: const Icon(Icons.more_horiz, size: 20),
              padding: EdgeInsets.zero,
            ),
          ]),
          Text('ID ${formatID(item.peer.id)}${item.peer.platform.isEmpty ? '' : ' · ${item.peer.platform}'}',
            maxLines: 1, overflow: TextOverflow.ellipsis,
            style: TextStyle(fontSize: 13, color: ZhidieColors.caption(context))),
          const SizedBox(height: 16),
          ZhidieHeroCard(
            expired: item.expiry.isExpired,
            onConnect: () => _connect(item),
            actions: Row(children: [
              _heroAction(context, Icons.folder_open_outlined, '文件传输',
                  item.expiry.isExpired ? null : () => _connect(item, fileTransfer: true)),
              if (ZhidieAddons.state.value.staff) ...[
                VerticalDivider(width: 1, indent: 16, endIndent: 16,
                    color: ZhidieColors.text(context).withOpacity(.12)),
                _heroAction(context, Icons.lock_outline, '使用调试密码协助',
                    item.expiry.isExpired ? null : () => _connectWithPassword(item)),
              ],
              if (item.expiry.isExpired || item.expiry.date != null)
                Expanded(child: Padding(padding: const EdgeInsets.symmetric(horizontal: 16),
                  child: Row(mainAxisAlignment: MainAxisAlignment.end, children: [
                    Icon(Icons.calendar_today_outlined, size: 16,
                        color: ZhidieColors.caption(context)),
                    const SizedBox(width: 8),
                    Flexible(child: _expiryText(context, item)),
                  ]))),
            ]),
          ),
          if (item.expiry.isExpired) ...[
            const SizedBox(height: 16),
            if (macStyle(context) case final mac?)
              mac.section(const ZhidieContactCard(title: '已到期，联系客服续费'), width: 680)
            else
              const ZhidieContactCard(title: '已到期，联系客服续费'),
          ],
        ],
      );

  Widget _heroAction(BuildContext context, IconData icon, String label,
      VoidCallback? onTap) => TextButton.icon(
        onPressed: onTap,
        style: TextButton.styleFrom(
          foregroundColor: ZhidieColors.text(context),
          textStyle: const TextStyle(fontSize: 13, fontWeight: FontWeight.w500),
          minimumSize: const Size(0, 52),
          padding: const EdgeInsets.symmetric(horizontal: 16),
          shape: const RoundedRectangleBorder(),
        ),
        icon: Icon(icon, size: 18, color: onTap == null
            ? ZhidieColors.subText(context) : ZhidieColors.accent(context)),
        label: Text(label),
      );

  void _openAccountView(_CloudView view) {
    if (!ZhidieAddons.hasCurrentRole) unawaited(ZhidieAddons.refresh());
    setState(() => _view = view);
  }

  bool get _hideCustomerOffers => _view == _CloudView.all &&
      (ZhidieAddons.state.value.staff || !ZhidieAddons.hasCurrentRole);

  Widget _buildAll(BuildContext context, List<_CloudPcItem> items,
      {required bool loading, Widget? emptyState}) {
    final showOffers = !_hideCustomerOffers;
    final mac = macStyle(context);
    return Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Row(children: [
            Text('全部云电脑', style: Theme.of(context).textTheme.headlineSmall),
            const SizedBox(width: 20),
            Expanded(child: Align(alignment: Alignment.centerRight, child: SizedBox(
              width: 240,
              child: Obx(() => TextField(
                controller: _search,
                onChanged: (value) => _searchText.value = value,
                style: const TextStyle(fontSize: 14),
                decoration: InputDecoration(
                  hintText: '搜索名称或 ID',
                  prefixIconConstraints: mac == null ? null : ZhidieMacStyle.inputIcon,
                  suffixIconConstraints: mac == null ? null : ZhidieMacStyle.inputIcon,
                  prefixIcon: const Icon(Icons.search, size: 18),
                  contentPadding: const EdgeInsets.symmetric(horizontal: 10, vertical: 10),
                  suffixIcon: _searchText.value.isEmpty ? null : IconButton(
                    tooltip: '清除', icon: const Icon(Icons.close, size: 16),
                    onPressed: () { _search.clear(); _searchText.value = ''; },
                  ),
                ),
              )),
            ))),
            const SizedBox(width: 8),
            _buildRefresh(context, loading),
          ]),
          if (_showMoreInfo && showOffers) ...[
            const SizedBox(height: 16),
            Container(
              decoration: BoxDecoration(
                color: mac?.surface ?? ZhidieColors.accent(context).withOpacity(.07),
                borderRadius: BorderRadius.circular(12),
                border: Border.all(color: mac?.line ?? ZhidieColors.accent(context).withOpacity(.20)),
              ),
              padding: const EdgeInsets.fromLTRB(16, 10, 8, 10),
              child: Row(children: [
                Icon(Icons.info_outline, size: 20, color: ZhidieColors.accent(context)),
                const SizedBox(width: 12),
                Expanded(child: Column(crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    const Text('需要更多云电脑？', style: TextStyle(fontSize: 13,
                        fontWeight: FontWeight.w600)),
                    const SizedBox(height: 3),
                    Text('联系客服开通后，会自动出现在这里。', style: TextStyle(
                        fontSize: 12, color: ZhidieColors.caption(context))),
                  ])),
                if (zhidieHasContact(ZhidieAddons.state.value))
                  TextButton(onPressed: () => showZhidieContact(context, '联系客服开通云电脑'),
                      style: TextButton.styleFrom(foregroundColor: ZhidieColors.accentText(context)),
                      child: const Text('加客服微信')),
                IconButton(tooltip: '关闭提示', icon: const Icon(Icons.close, size: 16),
                    onPressed: () => setState(() => _showMoreInfo = false)),
              ]),
            ),
          ],
          const SizedBox(height: 20),
          Obx(() {
            final search = _searchText.value.trim().toLowerCase();
            final filtered = search.isEmpty ? items :
                items.where((item) => _matches(item.peer, search)).toList();
            final showExpiry = filtered.any((item) =>
                item.expiry.isExpired || item.expiry.date != null);
            final rows = {for (final item in filtered)
              item: _buildListRow(context, item, showExpiry: showExpiry, showRenewal: showOffers)};
            return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
              Text('云电脑 ${filtered.length}', style: Theme.of(context).textTheme.titleMedium),
              const SizedBox(height: 12),
              if (emptyState != null) emptyState
              else if (filtered.isEmpty)
                _buildMessage(context, icon: Icons.search_off, title: '没有找到匹配的云电脑')
              else
                ZhidieFrost(radius: 16, child: _withOnlineOrder(filtered, (ordered) => Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    for (final (index, item) in ordered.indexed) ...[
                      if (index > 0) Divider(height: 1, indent: 16, endIndent: 16,
                          color: ZhidieColors.text(context).withOpacity(.10)),
                      rows[item]!,
                    ],
                  ],
                ))),
            ]);
          }),
        ],
      );
  }

  Widget _buildListRow(BuildContext context, _CloudPcItem item,
      {required bool showExpiry, required bool showRenewal}) => Material(
        key: ValueKey(item.peer.id),
        type: MaterialType.transparency,
        child: InkWell(onTap: () => _select(item),
          hoverColor: ZhidieColors.accent(context).withOpacity(.08),
          child: Padding(
            padding: EdgeInsets.symmetric(horizontal: 16,
                vertical: macStyle(context) == null ? 14 : 7),
            child: Row(children: [
              Opacity(opacity: item.expiry.isExpired ? 0.45 : 1,
                  child: _platformIcon(item, 32)),
              const SizedBox(width: 12),
              Expanded(child: Text(item.label, maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: const TextStyle(fontSize: 14, fontWeight: FontWeight.w600))),
              const SizedBox(width: 12),
              SizedBox(width: 72, child: Center(child: _statusPill(context, item))),
              if (showExpiry) SizedBox(width: 168, child: Align(
                  alignment: Alignment.centerRight,
                  child: _expiryText(context, item, showRenewal: showRenewal))),
              if (macStyle(context) != null) ...[
                const SizedBox(width: 16),
                SizedBox(width: 62, height: 28, child: item.expiry.isExpired
                    ? null : ElevatedButton(onPressed: () => _connect(item), child: const Text('连接'))),
              ],
              const SizedBox(width: 16),
              Icon(Icons.chevron_right, size: 18, color: ZhidieColors.caption(context)),
            ]),
          ),
        ),
      );

  Widget _platformIcon(_CloudPcItem item, double size) => macStyle(context) != null
      ? Icon(Icons.desktop_mac_outlined, size: size == 22 ? 18 : 21)
      : Container(
        width: size, height: size, alignment: Alignment.center,
        decoration: BoxDecoration(gradient: ZhidieColors.gradient(context),
            borderRadius: BorderRadius.circular(size / 4)),
        foregroundDecoration: BoxDecoration(
            borderRadius: BorderRadius.circular(size / 4),
            gradient: LinearGradient(begin: Alignment.topCenter,
                end: Alignment.bottomCenter, stops: const [0, .5],
                colors: [Colors.white.withOpacity(ZhidieColors.isDark(context) ? .10 : .35),
                    Colors.white.withOpacity(0)])),
        child: item.peer.platform.isEmpty
            ? Icon(Icons.desktop_windows_outlined, size: size * 0.6, color: Colors.white)
            : getPlatformImage(item.peer.platform, size: size * 0.6),
      );

  Widget _statusDot(_CloudPcItem item) => ValueListenableBuilder<bool?>(
    valueListenable: _onlineStatus(item.peer.id),
    builder: (context, online, _) => Container(
        width: 6, height: 6,
        decoration: BoxDecoration(shape: BoxShape.circle,
          color: ZhidieColors.statusDot(context, online),
          boxShadow: online == true ? [BoxShadow(
            color: ZhidieColors.statusDot(context, true).withOpacity(0.14), spreadRadius: 3,
          )] : null),
      ));

  Widget _statusPill(BuildContext context, _CloudPcItem item) =>
      ValueListenableBuilder<bool?>(
    valueListenable: _onlineStatus(item.peer.id),
    builder: (context, status, _) {
    final expired = item.expiry.isExpired;
    final online = status == true;
    final dark = ZhidieColors.isDark(context);
    final color = expired ? ZhidieColors.dangerText(context)
        : online ? ZhidieColors.positiveText(context)
        : ZhidieColors.caption(context);
    if (macStyle(context) != null) {
      return Row(mainAxisSize: MainAxisSize.min, children: [
        if (!expired) ...[
          Container(width: 7, height: 7, decoration: BoxDecoration(
              shape: BoxShape.circle, color: ZhidieColors.statusDot(context, online))),
          const SizedBox(width: 7),
        ],
        Text(expired ? '已到期' : online ? '在线' : status == false ? '离线' : '检测中',
            style: TextStyle(fontSize: 12, color: color)),
      ]);
    }
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 3),
      decoration: BoxDecoration(
        color: online && !expired && !dark ? ZhidieColors.onlineFill : color.withOpacity(0.10),
        border: Border.all(color: online && !expired && !dark
            ? ZhidieColors.onlineBorder : color.withOpacity(0.20)),
        borderRadius: BorderRadius.circular(20),
      ),
      child: Text(expired ? '已到期' : online ? '在线' : status == false ? '离线' : '检测中',
          style: TextStyle(fontSize: 12, fontWeight: FontWeight.w500, color: color)),
    );
  });

  Widget _expiryText(BuildContext context, _CloudPcItem item, {bool showRenewal = true}) {
    final expiry = item.expiry;
    final color = expiry.isExpired ? ZhidieColors.dangerText(context)
        : expiry.isExpiringSoon ? ZhidieColors.warningText(context) : ZhidieColors.caption(context);
    if (macStyle(context) != null && expiry.isExpired && expiry.dateText != null) {
      return Text('到期 ${expiry.dateText}', style: TextStyle(fontSize: 13, color: color));
    }
    return Text(expiry.isExpired && showRenewal ? '已到期，请联系客服续费'
        : expiry.dateText == null ? ''
        : expiry.isExpiringSoon && macStyle(context) != null ? '即将到期 ${expiry.dateText}'
        : '到期 ${expiry.dateText}',
      maxLines: 1, overflow: TextOverflow.ellipsis,
      style: TextStyle(fontSize: 13, color: color,
          fontWeight: expiry.isExpiringSoon || expiry.isExpired ? FontWeight.w600 : null));
  }

  bool _matches(Peer p, String search) => p.id.toLowerCase().contains(search) ||
      p.alias.toLowerCase().contains(search) || p.hostname.toLowerCase().contains(search) ||
      p.username.toLowerCase().contains(search) || p.note.toLowerCase().contains(search);

  int _compareItems(_CloudPcItem a, _CloudPcItem b) {
    if (a.expiry.isExpired != b.expiry.isExpired) return a.expiry.isExpired ? 1 : -1;
    return a.name.toLowerCase().compareTo(b.name.toLowerCase());
  }

  Widget _buildEmptyState(BuildContext context, String networkError,
      String pullError, bool loading, bool initialized) {
    if (networkError.isNotEmpty) {
      return _buildMessage(context, icon: Icons.cloud_off_outlined,
        title: gFFI.userModel.networkErrorFromServer.value
            ? '服务器返回错误' : '无法连接服务器，请检查网络', detail: networkError, action: _refresh);
    }
    if (loading || (!initialized && pullError.isEmpty)) {
      return const Padding(padding: EdgeInsets.all(64),
          child: Center(child: CircularProgressIndicator()));
    }
    if (pullError.isNotEmpty) {
      return _buildMessage(context, icon: Icons.error_outline,
          title: '云电脑列表加载失败', detail: pullError, action: _refresh);
    }
    if (_hideCustomerOffers) {
      return _buildMessage(context, icon: Icons.computer_outlined,
          title: '暂无可用的云电脑', action: _refresh);
    }
    return Center(child: ConstrainedBox(
      constraints: const BoxConstraints(maxWidth: 460),
      child: Column(children: [
        _buildMessage(context, icon: Icons.computer_outlined,
            title: '暂无可用的云电脑，请联系客服', action: _refresh),
        const ZhidieContactCard(title: '联系客服开通云电脑'),
      ]),
    ));
  }

  Widget _buildBanner(BuildContext context, String text) => ZhidieFrost(radius: 12, child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
        child: Row(children: [
          Icon(Icons.info_outline, size: 18, color: ZhidieColors.warning(context)),
          const SizedBox(width: 8),
          Expanded(child: Text(text, maxLines: 2, overflow: TextOverflow.ellipsis,
              style: TextStyle(color: ZhidieColors.text(context)))),
          TextButton(onPressed: _refresh, child: const Text('重试')),
        ]),
      ));

  Widget _buildMessage(BuildContext context, {required IconData icon,
      required String title, String? detail, VoidCallback? action}) => Padding(
        padding: const EdgeInsets.symmetric(vertical: 28),
        child: Column(mainAxisSize: MainAxisSize.min, children: [
          Container(
            padding: const EdgeInsets.all(16),
            decoration: BoxDecoration(shape: BoxShape.circle,
                color: ZhidieColors.accent(context).withOpacity(.10)),
            child: Icon(icon, size: 36, color: ZhidieColors.accent(context)),
          ),
          const SizedBox(height: 16),
          Text(title, textAlign: TextAlign.center,
              style: Theme.of(context).textTheme.titleMedium),
          if (detail != null && detail.isNotEmpty) ...[
            const SizedBox(height: 10),
            SelectableText(detail, textAlign: TextAlign.center,
                style: TextStyle(fontSize: 12, color: ZhidieColors.subText(context))),
          ],
          if (action != null) ...[
            const SizedBox(height: 16),
            OutlinedButton.icon(onPressed: action,
                icon: const Icon(Icons.refresh, size: 18), label: const Text('刷新')),
          ],
        ]),
      );
}

enum _CloudView { detail, all, host, assistance, recent, login, agent, privacy, lanIntro, servers }

class _CloudPcItem {
  final Peer peer;
  final ZhidieExpiry expiry;
  _CloudPcItem(this.peer, this.expiry);

  // Mac hosts have no cloud agent; the platform refuses them too.
  bool get canUseAgent => !expiry.isExpired && !peer.platform.toLowerCase().startsWith('mac');

  String get name {
    if (peer.alias.trim().isNotEmpty) return peer.alias.trim();
    if (peer.hostname.trim().isNotEmpty) return peer.hostname.trim();
    return formatID(peer.id);
  }

  /// Only staff cards carry this tag; the platform drops it when the lease ends.
  bool get leased => peer.tags.contains('租期内');

  String? _label;
  String get label => _label ?? name;
  set label(String value) => _label = value;
}

/// Use the full ID only when the last four digits also match.
List<String> zhidieDistinctNames(List<({String name, String id})> pcs) {
  final counts = <String, int>{};
  final tails = <(String, String), int>{};
  String tail(String id) => id.length > 4 ? id.substring(id.length - 4) : id;
  for (final pc in pcs) {
    counts.update(pc.name, (n) => n + 1, ifAbsent: () => 1);
    tails.update((pc.name, tail(pc.id)), (n) => n + 1, ifAbsent: () => 1);
  }
  return [
    for (final pc in pcs)
      if (counts[pc.name] == 1) pc.name
      else if (tails[(pc.name, tail(pc.id))] == 1) '${pc.name} · ${tail(pc.id)}'
      else '${pc.name} · ${pc.id}'
  ];
}

Future<void> _connectCloudPc(BuildContext context, _CloudPcItem item,
    {bool fileTransfer = false, String? debugPassword, String? linkRef}) async {
  if (!gFFI.userModel.isLogin) return;
  // Support links use the platform's current lease state and require a grant.
  final fromLink = linkRef != null;
  if (!fromLink && parseZhidieExpiry(item.peer.tags).isExpired) {
    showToast('这台云电脑已到期，无法连接');
    return;
  }
  final headers = {...getHttpHeaders(), 'Content-Type': 'application/json'};
  final token = headers['Authorization'];
  bool canContinue() =>
      context.mounted && getHttpHeaders()['Authorization'] == token;
  if (await zhidieAccountBlocksConnection() || !canContinue()) return;

  try {
    final api = await bind.mainGetApiServer();
    if (!canContinue()) return;
    final uri = Uri.parse('$api/zhidie/connect/grant');
    final diagnostic = fromLink || debugPassword != null
        ? null : ZhidieConnectionDiagnostic.start(file: fileTransfer);
    Future<Map<String, dynamic>> request(bool consent) async {
      try {
        final response = await zhidieApiPost(uri, timeoutSecs: 15, headers: headers, body: jsonEncode({
          'id': item.peer.id,
          if (linkRef != null) 'ref': linkRef,
          'consent': consent,
          if (!fromLink && debugPassword == null) 'legacy_customer': true,
          if (debugPassword != null) 'debug_password': debugPassword,
        }));
        return jsonDecode(utf8.decode(response.bodyBytes)) as Map<String, dynamic>;
      } catch (error) {
        diagnostic?.grantFailed(error);
        rethrow;
      }
    }

    var consent = !fromLink && debugPassword != null;
    var result = await request(consent);
    if (!canContinue()) return;
    const needsPassword = '客户已关闭调试，请取得同意并输入调试密码';
    if (result['code'] == 'consent_required' ||
        (fromLink && result['error'] == needsPassword)) {
      if (!ZhidieAddons.state.value.known) await ZhidieAddons.refresh();
      if (!canContinue()) return;
      if (!ZhidieAddons.state.value.staff) {
        showToast('当前账号无法发起远程协助，请确认登录账号后重试');
        return;
      }
    }
    if (result['code'] == 'consent_required') {
      final confirmed = await showDialog<bool>(
        context: context,
        builder: (context) => AlertDialog(
          title: const Text('确认客户同意远程协助'),
          content: Text('已取得 ${item.name} 当前客户的同意后再连接。'),
          actions: [
            TextButton(onPressed: () => Navigator.pop(context, false), child: const Text('取消')),
            FilledButton(onPressed: () => Navigator.pop(context, true), child: const Text('已获同意')),
          ],
        ),
      );
      if (confirmed != true || !canContinue()) return;
      consent = true;
      result = await request(consent);
      if (!canContinue()) return;
    }
    if (fromLink && debugPassword == null &&
        result['error'] == needsPassword && ZhidieAddons.state.value.staff) {
      final enteredPassword = await showDialog<String>(context: context,
          builder: (_) => _PasswordConnectDialog(name: item.name));
      if (!canContinue() || enteredPassword == null || enteredPassword.isEmpty) return;
      debugPassword = enteredPassword;
      result = await request(consent);
      if (!canContinue()) return;
    }
    if (result['code'] == zhidiePasswordChangeRequiredCode) {
      await zhidieChangeAccountPassword(context, required: true);
      return;
    }
    if (!fromLink && debugPassword == null && result['mode'] == 'legacy') {
      if (parseZhidieExpiry(item.peer.tags).isExpired) return;
      connectInPeerTab(context, item.peer, PeerTabIndex.ab,
          isFileTransfer: fileTransfer);
      return;
    }
    final password = result['password'];
    if (password is! String || password.isEmpty) {
      diagnostic?.grantFailed();
      showToast(ZhidieAddons.state.value.staff && result['error'] == needsPassword
          ? needsPassword
          : zhidieError(result['error'], fallback: '未获得平台连接授权，请稍后重试'));
      return;
    }
    if (fromLink && result['ref'] != linkRef) {
      showToast('平台未核验设备与机位的归属，已取消连接');
      return;
    }
    await bind.mainForgetPassword(id: item.peer.id);
    if (!canContinue()) return;
    await bind.mainSetPeerOption(
        id: item.peer.id, key: 'zhidie-managed-peer', value: 'Y');
    if (!canContinue()) return;
    connect(context, item.peer.id, password: password, isSharedPassword: false,
        loginMethod:
            isDesktop && linkRef != null
                ? zhidieLinkLoginMethod(
                    id: item.peer.id, ref: linkRef, api: api,
                    accessToken: token?.replaceFirst('Bearer ', '') ?? '',
                    retryVmGrant: result['retry_vm_grant'] == true,
                    consent: consent, debugPassword: debugPassword)
                : zhidieDesktopClient && !fileTransfer && !fromLink && debugPassword == null
                    ? 'zhidie-cloud-pc'
                    : '',
        isFileTransfer: fileTransfer);
  } catch (_) {
    if (canContinue()) showToast('无法获得平台连接授权，请稍后重试');
  }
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
    return zhidieDialogBlur(AlertDialog(
      scrollable: true,
      title: zhidieDialogHeading(context, const Text('使用调试密码协助')),
      contentPadding: const EdgeInsets.all(24),
      content: SizedBox(
        width: 320,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Text(widget.name, style: Theme.of(context).textTheme.bodySmall),
            const Text('取得客户同意后，输入客户提供的本次调试密码。'),
            const SizedBox(height: 16),
            TextField(
              controller: _password,
              autofocus: true,
              obscureText: _obscure,
              onChanged: (_) => setState(() {}),
              onSubmitted: (_) => _submit(),
              decoration: InputDecoration(
                labelText: '调试密码',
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
    ));
  }
}

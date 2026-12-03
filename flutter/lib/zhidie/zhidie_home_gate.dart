import 'package:flutter/material.dart';
import 'package:get/get.dart';

import '../common.dart';
import '../desktop/pages/desktop_home_page.dart' show setPasswordDialog;
import '../models/platform_model.dart';
import 'zhidie_cloud_pc_page.dart';
import 'zhidie_host_page.dart';
import 'zhidie_login_page.dart';

/// Local option: 'Y' when this machine is used as a controlled cloud PC.
const kZhidieHostModeOption = 'zhidie-host-mode';

/// Wraps the upstream home page of the desktop main window. Customers see the
/// login page, 我的云电脑 or 本机被控; the upstream page stays mounted.
/// The host build (conn-type incoming) skips this gate entirely.
Widget zhidieHomeGate(Widget home) {
  if (!isDesktop || bind.isIncomingOnly() || bind.isDisableAccount()) {
    return home;
  }
  return ZhidieHomeGate(key: const ValueKey('zhidie-home-gate'), home: home);
}

Widget zhidieCustomerTitleActions(Widget child) {
  if (!isWindows || bind.isIncomingOnly() || bind.isDisableAccount()) return child;
  return Obx(() => gFFI.userModel.isLogin ? const SizedBox.shrink() : child);
}

class ZhidieHomeGate extends StatefulWidget {
  final Widget home;
  const ZhidieHomeGate({Key? key, required this.home}) : super(key: key);

  @override
  State<ZhidieHomeGate> createState() => _ZhidieHomeGateState();
}

class _ZhidieHomeGateState extends State<ZhidieHomeGate>
    with AutomaticKeepAliveClientMixin {
  late final RxBool _hostMode =
      (bind.mainGetLocalOption(key: kZhidieHostModeOption) == 'Y').obs;

  @override
  bool get wantKeepAlive => true;

  Future<void> _setHostMode(bool on) async {
    _hostMode.value = on;
    await bind.mainSetLocalOption(
        key: kZhidieHostModeOption, value: on ? 'Y' : '');
  }

  @override
  Widget build(BuildContext context) {
    super.build(context);
    return Obx(() {
      final hostMode = _hostMode.value;
      final loggedIn = gFFI.userModel.isLogin;
      final Widget cover = loggedIn
          ? const ZhidieCloudPcPage(key: ValueKey('zhidie-cloud-pc'))
          : hostMode
              ? ZhidieLocalHostPage(
                  key: const ValueKey('zhidie-local-host'),
                  onCustomerLogin: () => _setHostMode(false),
                  onManagePassword: setPasswordDialog,
                )
              : ZhidieLoginPage(
                  key: const ValueKey('zhidie-login'),
                  onUseAsHost: () => _setHostMode(true),
                );
      // The upstream home page stays mounted: its initState registers the
      // main window's multi-window handlers and uni links.
      return Stack(
        children: [
          Positioned.fill(
            child: ExcludeFocus(
              excluding: true,
              child: TickerMode(
                enabled: false,
                child: Offstage(offstage: true, child: widget.home),
              ),
            ),
          ),
          Positioned.fill(child: cover),
        ],
      );
    });
  }
}

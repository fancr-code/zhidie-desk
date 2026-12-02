import 'package:flutter/material.dart';
import 'package:get/get.dart';

import '../common.dart';
import '../models/platform_model.dart';
import 'zhidie_cloud_pc_page.dart';
import 'zhidie_enroll.dart';
import 'zhidie_login_page.dart';
import 'zhidie_theme.dart';

/// Local option: 'Y' when this machine is used as a controlled cloud PC.
const kZhidieHostModeOption = 'zhidie-host-mode';

/// Wraps the upstream home page of the desktop main window. Customers see the
/// login page or 我的云电脑; host mode shows the upstream page unchanged.
Widget zhidieHomeGate(Widget home) {
  if (!isDesktop || bind.isIncomingOnly() || bind.isDisableAccount()) {
    return home;
  }
  return ZhidieHomeGate(key: const ValueKey('zhidie-home-gate'), home: home);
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
      final Widget? cover = hostMode
          ? null
          : loggedIn
              ? const ZhidieCloudPcPage(key: ValueKey('zhidie-cloud-pc'))
              : ZhidieLoginPage(
                  key: const ValueKey('zhidie-login'),
                  onUseAsHost: () => _setHostMode(true),
                );
      final covered = cover != null;
      // The upstream home page stays mounted: its initState registers the
      // main window's multi-window handlers and uni links.
      return Stack(
        children: [
          Positioned.fill(
            child: ExcludeFocus(
              excluding: covered,
              child: TickerMode(
                enabled: !covered,
                child: Offstage(offstage: covered, child: widget.home),
              ),
            ),
          ),
          if (cover != null) Positioned.fill(child: cover),
          if (hostMode)
            const Positioned(
              left: 8,
              bottom: 30,
              child: ZhidieEnrollButton(),
            ),
          if (hostMode)
            Positioned(
              left: 8,
              bottom: 4,
              child: TextButton.icon(
                key: const ValueKey('zhidie-customer-login'),
                onPressed: () => _setHostMode(false),
                icon: const Icon(Icons.person_outline, size: 16),
                label: const Text('客户登录', style: TextStyle(fontSize: 12)),
                style: TextButton.styleFrom(
                  foregroundColor: ZhidieColors.subText(context),
                ),
              ),
            ),
        ],
      );
    });
  }
}

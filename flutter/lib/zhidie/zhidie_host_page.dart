import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:get/get.dart';
import 'package:provider/provider.dart';

import '../common.dart';
import '../common/formatter/id_formatter.dart';
import '../desktop/pages/desktop_home_page.dart' show setPasswordDialog;
import '../models/platform_model.dart';
import '../models/server_model.dart';
import '../models/state_model.dart';
import 'zhidie_enroll.dart';
import 'zhidie_theme.dart';

/// Its measured content feeds the upstream incoming-only window sizing.
class ZhidieHostPane extends StatefulWidget {
  final GlobalKey contentKey;
  final VoidCallback onSizeChanged;
  final Widget helpCards;

  const ZhidieHostPane({
    Key? key,
    required this.contentKey,
    required this.onSizeChanged,
    required this.helpCards,
  }) : super(key: key);

  @override
  State<ZhidieHostPane> createState() => _ZhidieHostPaneState();
}

class _ZhidieHostPaneState extends State<ZhidieHostPane> {
  String? _boundName;

  @override
  Widget build(BuildContext context) {
    return SizedBox(
      width: 280,
      child: ColoredBox(
        color: ZhidieColors.page(context),
        child: SingleChildScrollView(
          child: NotificationListener<SizeChangedLayoutNotification>(
            onNotification: (_) {
              WidgetsBinding.instance.addPostFrameCallback((_) {
                if (widget.contentKey.currentContext != null && isInHomePage()) {
                  widget.onSizeChanged();
                }
              });
              return true;
            },
            child: SizeChangedLayoutNotifier(
              child: Container(
                key: widget.contentKey,
                padding: const EdgeInsets.all(16),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    const ZhidieBrandTitle(logoSize: 32, fontSize: 18),
                    const SizedBox(height: 8),
                    Text('云电脑被控端',
                        style: Theme.of(context).textTheme.bodySmall),
                    const SizedBox(height: 16),
                    if (!bind.mainIsInstalled() &&
                        !bind.isDisableInstallation()) ...[
                      _HostCard(
                        child: Column(
                          crossAxisAlignment: CrossAxisAlignment.stretch,
                          children: [
                            FilledButton.icon(
                              onPressed: () => bind.mainGotoInstall(),
                              icon: const Icon(Icons.download_outlined, size: 18),
                              label: const Text('安装到本机'),
                            ),
                            const SizedBox(height: 8),
                            Text('云电脑需要安装后才能开机自启、接入平台和局域网',
                                style: Theme.of(context).textTheme.bodySmall),
                          ],
                        ),
                      ),
                      const SizedBox(height: 12),
                    ],
                    const ZhidieHostStatus(),
                    const SizedBox(height: 12),
                    _Credentials(
                        managed: _boundName?.isNotEmpty == true,
                        offerFixedPassword: _boundName == '',
                        temporaryPasswordLabel: '临时密码 · 用一次即失效'),
                    const SizedBox(height: 12),
                    _HostCard(
                      child: ZhidieEnrollButton(
                        onBoundChanged: (name) {
                          if (mounted) setState(() => _boundName = name);
                        },
                      ),
                    ),
                    widget.helpCards,
                  ],
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class ZhidieLocalHostPage extends StatelessWidget {
  final VoidCallback onCustomerLogin;
  final VoidCallback onManagePassword;
  final bool embedded;

  const ZhidieLocalHostPage({
    Key? key,
    required this.onCustomerLogin,
    required this.onManagePassword,
    this.embedded = false,
  }) : super(key: key);

  @override
  Widget build(BuildContext context) {
    if (embedded) {
      return Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Text('本机被控', style: Theme.of(context).textTheme.headlineMedium),
          const SizedBox(height: 8),
          Text('将 ID 和临时密码提供给信任的人，即可远程协助本机。',
              style: TextStyle(color: ZhidieColors.subText(context))),
          const SizedBox(height: 20),
          const ZhidieHostStatus(),
          const SizedBox(height: 16),
          const _Credentials(flat: true),
          if (!bind.isDisableSettings() &&
              !isChangePermanentPasswordDisabled()) ...[
            const SizedBox(height: 16),
            Align(
              alignment: Alignment.centerLeft,
              child: OutlinedButton.icon(
                onPressed: onManagePassword,
                icon: const Icon(Icons.lock_outline, size: 18),
                label: const Text('管理固定密码'),
              ),
            ),
            const SizedBox(height: 6),
            Text('可设置、修改或移除固定密码，已有密码不回显。',
                style: Theme.of(context).textTheme.bodySmall),
          ],
        ],
      );
    }
    final dark = ZhidieColors.isDark(context);
    return Container(
      decoration: BoxDecoration(
        gradient: LinearGradient(
          begin: Alignment.topLeft,
          end: Alignment.bottomRight,
          colors: dark
              ? const [ZhidieColors.nightBlue, Color(0xFF102A5C)]
              : const [ZhidieColors.lightBackground, ZhidieColors.tealMist],
        ),
      ),
      child: Center(
        child: SingleChildScrollView(
          padding: const EdgeInsets.all(24),
          child: ConstrainedBox(
            constraints: const BoxConstraints(maxWidth: 480),
            child: _HostCard(
              padding: const EdgeInsets.all(28),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                mainAxisSize: MainAxisSize.min,
                children: [
                  const ZhidieBrandTitle(),
                  const SizedBox(height: 24),
                  Text('本机被控', style: Theme.of(context).textTheme.headlineMedium),
                  const SizedBox(height: 8),
                  Text('将 ID 和临时密码提供给信任的人，即可远程协助本机。',
                      style: TextStyle(color: ZhidieColors.subText(context))),
                  const SizedBox(height: 20),
                  const ZhidieHostStatus(),
                  const SizedBox(height: 16),
                  const _Credentials(flat: true),
                  if (!bind.isDisableSettings() &&
                      !isChangePermanentPasswordDisabled()) ...[
                    const SizedBox(height: 16),
                    OutlinedButton.icon(
                      onPressed: onManagePassword,
                      icon: const Icon(Icons.lock_outline, size: 18),
                      label: const Text('管理固定密码'),
                    ),
                    const SizedBox(height: 6),
                    Text('可设置、修改或移除固定密码，已有密码不回显。',
                        textAlign: TextAlign.center,
                        style: Theme.of(context).textTheme.bodySmall),
                  ],
                  const SizedBox(height: 20),
                  TextButton.icon(
                    key: const ValueKey('zhidie-customer-login'),
                    onPressed: onCustomerLogin,
                    icon: const Icon(Icons.person_outline, size: 18),
                    label: const Text('客户登录'),
                  ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class ZhidieHostStatus extends StatelessWidget {
  const ZhidieHostStatus({Key? key}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    return ChangeNotifierProvider.value(
      value: gFFI.serverModel,
      child: Consumer<ServerModel>(builder: (context, model, _) {
        // ServerModel already polls the same status_num as OnlineStatusWidget.
        final status = model.connectStatus == 1
            ? SvcStatus.ready
            : model.connectStatus == 0
                ? SvcStatus.connecting
                : SvcStatus.notReady;
        return Obx(() {
          final stopped = Get.find<RxBool>(tag: 'stop-service').value;
          final color = stopped || status == SvcStatus.connecting
              ? ZhidieColors.orange
              : status == SvcStatus.ready
                  ? ZhidieColors.online
                  : ZhidieColors.offline;
          final label = stopped
              ? '服务已停止'
              : status == SvcStatus.ready
                  ? '在线 · 可接受连接'
                  : status == SvcStatus.connecting
                      ? '正在连接服务'
                      : '离线 · 请检查网络';
          return Container(
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
            decoration: BoxDecoration(
              color: color.withOpacity(0.1),
              borderRadius: BorderRadius.circular(10),
            ),
            child: Row(
              children: [
                Icon(Icons.circle, size: 8, color: color),
                const SizedBox(width: 8),
                Expanded(
                    child: Text(label,
                        style: Theme.of(context).textTheme.labelMedium)),
                if (stopped)
                  TextButton(
                    onPressed: () => start_service(true),
                    style: TextButton.styleFrom(
                      minimumSize: const Size(0, 28),
                      padding: const EdgeInsets.symmetric(horizontal: 8),
                    ),
                    child: const Text('启动', style: TextStyle(fontSize: 12)),
                  ),
              ],
            ),
          );
        });
      }),
    );
  }
}

class _Credentials extends StatelessWidget {
  final bool flat;
  final bool managed;
  final bool offerFixedPassword;
  final String temporaryPasswordLabel;

  const _Credentials({
    this.flat = false,
    this.managed = false,
    this.offerFixedPassword = false,
    this.temporaryPasswordLabel = '临时密码',
  });

  @override
  Widget build(BuildContext context) {
    return ChangeNotifierProvider.value(
      value: gFFI.serverModel,
      child: Consumer<ServerModel>(builder: (context, model, _) {
        return Obx(() {
          final stopped = Get.find<RxBool>(tag: 'stop-service').value;
          final temporaryEnabled = !stopped &&
              model.approveMode != 'click' &&
              model.verificationMethod != kUsePermanentPassword;
          return _HostCard(
            flat: flat,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                _CredentialValue(
                    label: '本机 ID', controller: model.serverId, isId: true),
                if (managed) ...[
                  const SizedBox(height: 6),
                  Text('客户用账号一键连接，无需密码',
                      style: Theme.of(context).textTheme.bodySmall),
                ],
                const Divider(),
                _CredentialValue(
                  label: temporaryPasswordLabel,
                  controller: model.serverPasswd,
                  enabled: temporaryEnabled,
                  secondary: managed,
                  onRefresh: temporaryEnabled
                      ? () => bind.mainUpdateTemporaryPassword()
                      : null,
                ),
                if (!temporaryEnabled)
                  Text(stopped ? '启动服务后可用' : '当前验证方式未启用临时密码',
                      style: Theme.of(context).textTheme.bodySmall),
                if (offerFixedPassword &&
                    !bind.isDisableSettings() &&
                    !isChangePermanentPasswordDisabled()) ...[
                  const SizedBox(height: 12),
                  OutlinedButton.icon(
                    onPressed: () => setPasswordDialog(),
                    icon: const Icon(Icons.lock_outline, size: 18),
                    label: const Text('设置固定密码'),
                  ),
                ],
              ],
            ),
          );
        });
      }),
    );
  }
}

class _CredentialValue extends StatelessWidget {
  final String label;
  final TextEditingController controller;
  final bool enabled;
  final bool isId;
  final bool secondary;
  final VoidCallback? onRefresh;

  const _CredentialValue({
    required this.label,
    required this.controller,
    this.enabled = true,
    this.isId = false,
    this.secondary = false,
    this.onRefresh,
  });

  @override
  Widget build(BuildContext context) {
    return ValueListenableBuilder<TextEditingValue>(
      valueListenable: controller,
      builder: (context, value, _) {
        final ready = enabled &&
            value.text.isNotEmpty &&
            value.text != '-' &&
            value.text != translate('Generating ...');
        final rawValue = isId ? trimID(value.text) : value.text;
        Future<void> copy() async {
          await Clipboard.setData(ClipboardData(text: rawValue));
          showToast('已复制$label');
        }

        return Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(label, style: Theme.of(context).textTheme.bodySmall),
            const SizedBox(height: 4),
            Row(
              children: [
                Expanded(
                  child: InkWell(
                    onTap: ready ? copy : null,
                    borderRadius: BorderRadius.circular(6),
                    child: Padding(
                      padding: const EdgeInsets.symmetric(vertical: 6),
                      child: FittedBox(
                        fit: BoxFit.scaleDown,
                        alignment: Alignment.centerLeft,
                        child: Text(
                          ready
                              ? (isId ? formatID(rawValue) : rawValue)
                              : (enabled ? '正在获取…' : '未启用'),
                          style: TextStyle(
                            fontFamily: ready ? 'Consolas' : null,
                            fontFamilyFallback: const ['monospace'],
                            fontSize: ready ? (secondary ? 18 : 24) : 14,
                            height: 1.3,
                            fontWeight: FontWeight.w600,
                            color: secondary
                                ? ZhidieColors.subText(context)
                                : ZhidieColors.text(context),
                          ),
                        ),
                      ),
                    ),
                  ),
                ),
                IconButton(
                  tooltip: '复制$label',
                  constraints: const BoxConstraints.tightFor(width: 32, height: 32),
                  padding: EdgeInsets.zero,
                  onPressed: ready ? copy : null,
                  icon: const Icon(Icons.copy_outlined, size: 18),
                ),
                if (onRefresh != null)
                  IconButton(
                    tooltip: '刷新临时密码',
                    constraints: const BoxConstraints.tightFor(width: 32, height: 32),
                    padding: EdgeInsets.zero,
                    onPressed: onRefresh,
                    icon: const Icon(Icons.refresh, size: 18),
                  ),
              ],
            ),
          ],
        );
      },
    );
  }
}

class ZhidieHostHelpCard extends StatelessWidget {
  final String title;
  final String content;
  final String actionText;
  final VoidCallback onAction;
  final VoidCallback? onHelp;
  final VoidCallback? onClose;

  const ZhidieHostHelpCard({
    Key? key,
    required this.title,
    required this.content,
    required this.actionText,
    required this.onAction,
    this.onHelp,
    this.onClose,
  }) : super(key: key);

  @override
  Widget build(BuildContext context) {
    return Padding(
      padding: const EdgeInsets.only(top: 12),
      child: _HostCard(
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Row(children: [
              Icon(Icons.info_outline,
                  size: 18, color: ZhidieColors.accent(context)),
              const SizedBox(width: 8),
              Expanded(
                child: Text(title.isEmpty ? '完成设备设置' : translate(title),
                    style: Theme.of(context).textTheme.titleSmall),
              ),
              if (onClose != null)
                IconButton(
                  tooltip: '关闭提示',
                  onPressed: onClose,
                  constraints: const BoxConstraints.tightFor(width: 24, height: 24),
                  padding: EdgeInsets.zero,
                  icon: const Icon(Icons.close, size: 16),
                ),
            ]),
            if (content.isNotEmpty) ...[
              const SizedBox(height: 10),
              Text(translate(content).replaceAll('RustDesk', '知迭云电脑'),
                  style: Theme.of(context).textTheme.bodySmall),
            ],
            if (actionText.isNotEmpty) ...[
              const SizedBox(height: 12),
              ElevatedButton(
                  onPressed: onAction, child: Text(translate(actionText))),
            ],
            if (onHelp != null)
              TextButton(onPressed: onHelp, child: const Text('查看帮助')),
          ],
        ),
      ),
    );
  }
}

class _HostCard extends StatelessWidget {
  final Widget child;
  final EdgeInsetsGeometry padding;
  final bool flat;

  const _HostCard({
    required this.child,
    this.padding = const EdgeInsets.all(16),
    this.flat = false,
  });

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: padding,
      decoration: BoxDecoration(
        color: flat ? ZhidieColors.page(context) : ZhidieColors.card(context),
        borderRadius: BorderRadius.circular(12),
        border: flat
            ? null
            : Border.all(color: ZhidieColors.accent(context).withOpacity(0.08)),
        boxShadow: flat ? null : ZhidieColors.cardShadow(context),
      ),
      child: child,
    );
  }
}

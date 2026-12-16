import 'package:flutter/material.dart';
import 'package:get/get.dart';

import '../common.dart';
import '../common/widgets/dialog.dart';
import '../consts.dart';
import '../desktop/pages/file_manager_page.dart' show LocationStatus;
import '../desktop/widgets/menu_button.dart' as upstream;
import '../desktop/widgets/tabbar_widget.dart';
import '../models/file_model.dart';
import '../models/model.dart';
import 'zhidie_platform.dart';
import 'zhidie_glass.dart';
import 'zhidie_theme.dart';

RxString zhidieFileTabLabel(String id) => !zhidieDesktopClient
    ? DesktopTab.tablabelGetter(id)
    : '文件传输 · ${DesktopTab.tablabelGetter(id).value}'.obs;

double get zhidieFileRowHeight => zhidieMacClient ? 36
    : zhidieDesktopClient ? 34 : kDesktopFileTransferRowHeight;

class ZhidieFileTransferBody extends StatefulWidget {
  final FileModel model;
  final Widget local;
  final Widget remote;
  final Widget jobs;
  const ZhidieFileTransferBody({super.key, required this.model,
    required this.local, required this.remote, required this.jobs});

  @override
  State<ZhidieFileTransferBody> createState() => _FileTransferBodyState();
}

class _FileTransferBodyState extends State<ZhidieFileTransferBody> {
  bool? _expanded;

  Widget _transfer(FileController controller, bool upload) => Obx(() {
    final enabled = SelectedItems.valid(controller.selectedItems.items);
    final dark = ZhidieColors.isDark(context);
    void send() {
      controller.sendFiles(controller.selectedItems, controller.getOtherSideDirectoryData());
      controller.selectedItems.clear();
    }
    final mac = macStyle(context);
    if (mac != null) {
      return Column(mainAxisSize: MainAxisSize.min, children: [
        mac.toolButton(tooltip: upload ? '上传到云电脑' : '下载到本机',
            onPressed: enabled ? send : null,
            icon: upload ? Icons.arrow_forward_rounded : Icons.arrow_back_rounded),
        const SizedBox(height: 5),
        Text(upload ? '上传' : '下载', style: Theme.of(context).textTheme.bodySmall),
      ]);
    }
    final icon = Icon(upload ? Icons.arrow_forward_rounded : Icons.arrow_back_rounded,
      size: 23, color: enabled ? (upload ? Colors.white : ZhidieColors.accent(context))
          : ZhidieColors.subText(context).withOpacity(.4));
    final button = SizedBox(width: 48, height: 48, child: IconButton(
      tooltip: upload ? '上传到云电脑' : '下载到本机', onPressed: enabled ? send : null,
      icon: icon));
    return Column(mainAxisSize: MainAxisSize.min, children: [
      upload ? DecoratedBox(decoration: BoxDecoration(shape: BoxShape.circle,
        color: dark && !enabled ? ZhidieColors.darkAccent.withOpacity(.08) : null,
        gradient: dark ? (enabled ? ZhidieColors.darkBrandGradient : null)
            : LinearGradient(colors: [ZhidieColors.teal.withOpacity(enabled ? .92 : .25),
                ZhidieColors.deepTeal.withOpacity(enabled ? .92 : .25)]),
        border: Border.all(color: dark ? ZhidieColors.darkAccent.withOpacity(enabled ? .32 : .12)
            : Colors.white.withOpacity(.65))), child: button)
          : ZhidieFrost(radius: 24, child: button),
      const SizedBox(height: 7), Text(upload ? '上传' : '下载',
        style: TextStyle(fontSize: 12, color: ZhidieColors.subText(context))),
    ]);
  });

  @override
  Widget build(BuildContext context) => ZhidieBackdrop(child: Padding(
    padding: const EdgeInsets.fromLTRB(14, 12, 14, 12),
    child: Column(children: [
      Expanded(child: Row(children: [
        Expanded(child: widget.local),
        SizedBox(width: 70, child: Column(mainAxisAlignment: MainAxisAlignment.center,
          children: [_transfer(widget.model.localController, true),
            const SizedBox(height: 26), _transfer(widget.model.remoteController, false)])),
        Expanded(child: widget.remote),
      ])),
      const SizedBox(height: 12),
      Obx(() {
        final count = widget.model.jobController.jobTable.length;
        final expanded = _expanded ?? (count > 0);
        return ZhidieFrost(radius: 16, child: Column(mainAxisSize: MainAxisSize.min,
          children: [
            InkWell(borderRadius: BorderRadius.circular(16),
              onTap: () => setState(() => _expanded = !expanded),
              child: SizedBox(height: 38, child: Padding(
                padding: const EdgeInsets.symmetric(horizontal: 14),
                child: Row(children: [
                  Icon(Icons.swap_horiz_rounded, size: 18, color: ZhidieColors.accent(context)),
                  const SizedBox(width: 8), Text(count == 0 ? '传输队列：暂无任务' : '传输队列：$count 项任务',
                    style: const TextStyle(fontSize: 12)), const Spacer(),
                  Icon(expanded ? Icons.keyboard_arrow_up_rounded : Icons.keyboard_arrow_down_rounded,
                    size: 18, color: ZhidieColors.subText(context)),
                ])))),
            if (expanded) SizedBox(height: (MediaQuery.sizeOf(context).height * .25).clamp(80.0, 150.0).toDouble(),
              child: count == 0 ? Center(child: Text('暂无任务',
                style: TextStyle(fontSize: 12, color: ZhidieColors.subText(context)))) : widget.jobs),
          ]));
      }),
    ])));
}

Widget zhidieFilePane(Widget child) => !zhidieDesktopClient ? child
    : ZhidieFrost(radius: 16, child: child);

Widget zhidieFileHeader({required FileController controller, required FFI ffi,
    required Rx<LocationStatus> status, required FocusNode locationFocus,
    required Widget Function() bread, required Widget Function() path,
    required Widget more, required VoidCallback clearSearch}) => Obx(() =>
  ZhidieFilePaneHeader(controller: controller, ffi: ffi, more: more,
    searching: status.value == LocationStatus.fileSearchBar,
    path: status.value == LocationStatus.bread ? bread() : path(),
    onPathTap: () {
      status.value = status.value == LocationStatus.bread
          ? LocationStatus.pathLocation : LocationStatus.bread;
      if (status.value == LocationStatus.pathLocation) locationFocus.requestFocus();
    },
    onSearch: status.value == LocationStatus.pathLocation ? null : () {
      if (status.value == LocationStatus.fileSearchBar) {
        clearSearch();
        status.value = LocationStatus.bread;
      } else {
        status.value = LocationStatus.fileSearchBar;
        locationFocus.requestFocus();
      }
    }));

class ZhidieFilePaneHeader extends StatelessWidget {
  final FileController controller;
  final FFI ffi;
  final Widget path;
  final Widget more;
  final VoidCallback onPathTap;
  final VoidCallback? onSearch;
  final bool searching;
  const ZhidieFilePaneHeader({super.key, required this.controller, required this.ffi,
    required this.path, required this.more, required this.onPathTap,
    required this.onSearch, required this.searching});

  Widget _icon(BuildContext context, IconData icon, String label, VoidCallback? action) =>
    ZhidieFileMenuButton(tooltip: label, color: Colors.transparent,
      hoverColor: ZhidieColors.accent(context).withOpacity(.08), onPressed: action,
      child: Icon(icon, size: 17));

  @override
  Widget build(BuildContext context) => Column(
    crossAxisAlignment: macStyle(context) != null
        ? CrossAxisAlignment.stretch : CrossAxisAlignment.start,
    children: [
      Wrap(alignment: WrapAlignment.spaceBetween, crossAxisAlignment: WrapCrossAlignment.center,
        runSpacing: 8, children: [
        Row(mainAxisSize: MainAxisSize.min, children: [
        Icon(controller.isLocal ? Icons.laptop_windows_rounded : Icons.cloud_outlined,
          size: 21, color: macStyle(context)?.secondary ?? ZhidieColors.accent(context)), const SizedBox(width: 8),
        Text(controller.isLocal ? '本机' : '云电脑',
          style: const TextStyle(fontSize: 15, fontWeight: FontWeight.w600)),
        ]),
        Wrap(runSpacing: 4, children: [
        _icon(context, searching ? Icons.close_rounded : Icons.search_rounded,
          searching ? '清除搜索' : '搜索', onSearch),
        _icon(context, Icons.refresh_rounded, '刷新', () => controller.refresh()),
        _icon(context, Icons.create_new_folder_outlined, '新建文件夹', () => _createFolder()),
        _icon(context, Icons.home_outlined, '主目录', () => controller.goToHomeDirectory()),
        Obx(() => _icon(context, Icons.delete_outline_rounded, '删除',
          SelectedItems.valid(controller.selectedItems.items) ? () async {
            await controller.removeAction(controller.selectedItems);
            controller.selectedItems.clear();
          } : null)),
        more,
        ]),
      ]),
      const SizedBox(height: 10),
      ZhidieFrost(radius: 16, child: SizedBox(height: 34, child: Row(children: [
        _icon(context, Icons.arrow_back_rounded, '返回', () {
          controller.selectedItems.clear(); controller.goBack();
        }),
        _icon(context, Icons.arrow_upward_rounded, '上一级', () {
          controller.selectedItems.clear(); controller.goToParentDirectory();
        }),
        Expanded(child: GestureDetector(behavior: HitTestBehavior.opaque,
          onTap: onPathTap, child: path)),
        const SizedBox(width: 5),
      ]))),
      const SizedBox(height: 10),
    ]);

  void _createFolder() {
    final name = TextEditingController();
    String? errorText;
    late StateSetter updateDialog;
    void clearError() {
      if (errorText != null) updateDialog(() => errorText = null);
    }
    name.addListener(clearError);
    ffi.dialogManager.show((setState, close, context) {
      updateDialog = setState;
      void submit() {
        if (name.text.isEmpty) return;
        if (!PathUtil.validName(name.text, controller.options.value.isWindows)) {
          setState(() => errorText = translate('Invalid folder name'));
          return;
        }
        controller.createDir(PathUtil.join(controller.directory.value.path,
          name.text, controller.options.value.isWindows));
        close();
      }
      void cancel() => close(false);
      return CustomAlertDialog(title: Text(translate('Create Folder')),
        content: TextFormField(controller: name, autofocus: true,
          decoration: InputDecoration(labelText: translate('Please enter the folder name'),
            errorText: errorText)),
        actions: [dialogButton('Cancel', onPressed: cancel, isOutline: true),
          dialogButton('Ok', onPressed: submit)], onSubmit: submit, onCancel: cancel);
    }).whenComplete(() => name.removeListener(clearError));
  }
}

class ZhidieFileMenuButton extends StatelessWidget {
  final GestureTapCallback? onPressed;
  final Color color;
  final Color hoverColor;
  final Color? splashColor;
  final Widget child;
  final String? tooltip;
  final EdgeInsetsGeometry padding;
  final bool enableFeedback;
  const ZhidieFileMenuButton({super.key, required this.onPressed, required this.color,
    required this.hoverColor, required this.child, this.splashColor, this.tooltip = '',
    this.padding = const EdgeInsets.symmetric(horizontal: 3, vertical: 6), this.enableFeedback = true});

  @override
  Widget build(BuildContext context) => !zhidieDesktopClient
    ? upstream.MenuButton(onPressed: onPressed, color: color, hoverColor: hoverColor,
        child: child, splashColor: splashColor, tooltip: tooltip, padding: padding,
        enableFeedback: enableFeedback)
    : macStyle(context) != null
    ? IconButton(tooltip: tooltip, onPressed: onPressed, enableFeedback: enableFeedback,
        padding: EdgeInsets.zero, constraints: const BoxConstraints.tightFor(width: 32, height: 28),
        icon: ColorFiltered(colorFilter: ColorFilter.mode(
            onPressed == null ? ZhidieColors.subText(context).withOpacity(.4)
                : ZhidieColors.subText(context), BlendMode.srcIn), child: child))
    : Padding(padding: const EdgeInsets.symmetric(horizontal: 2),
        child: ZhidieFrost(radius: 14, child: SizedBox(width: 28, height: 28,
          child: IconButton(tooltip: tooltip, padding: const EdgeInsets.all(5),
            onPressed: onPressed, enableFeedback: enableFeedback,
            style: IconButton.styleFrom(hoverColor: ZhidieColors.accent(context).withOpacity(.08)),
            icon: ColorFiltered(colorFilter: ColorFilter.mode(
              onPressed == null ? ZhidieColors.subText(context).withOpacity(.4)
                  : ZhidieColors.accent(context), BlendMode.srcIn),
              child: child)))));
}

class ZhidieFileRowHover extends StatefulWidget {
  final Widget child;
  const ZhidieFileRowHover({super.key, required this.child});
  @override
  State<ZhidieFileRowHover> createState() => _FileRowHoverState();
}

class _FileRowHoverState extends State<ZhidieFileRowHover> {
  bool _hover = false;
  @override
  Widget build(BuildContext context) => !zhidieDesktopClient ? widget.child : MouseRegion(
    onEnter: (_) => setState(() => _hover = true), onExit: (_) => setState(() => _hover = false),
    child: Container(foregroundDecoration: BoxDecoration(borderRadius: BorderRadius.circular(9),
      color: _hover ? ZhidieColors.accent(context).withOpacity(.08) : Colors.transparent), child: widget.child));
}

Color zhidieFileRowColor(BuildContext context, bool selected) => !zhidieDesktopClient
    ? selected ? MyTheme.button : Theme.of(context).cardColor
    : selected ? (ZhidieColors.isDark(context)
        ? ZhidieColors.darkSelected : ZhidieColors.teal.withOpacity(.14)) : Colors.transparent;

Color? zhidieFileTextColor(BuildContext context, bool selected) => zhidieDesktopClient
    ? ZhidieColors.text(context) : selected ? Colors.white : null;

Color zhidieFileDetailColor(BuildContext context, bool selected) => zhidieDesktopClient
    ? ZhidieColors.subText(context) : selected ? Colors.white70 : MyTheme.darkGray;

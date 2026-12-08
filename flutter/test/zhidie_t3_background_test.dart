import 'package:flutter/material.dart';
import 'package:flutter_hbb/zhidie/zhidie_t3_bridge.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  testWidgets('the background list remains visible after disconnect and stops by ID',
      (tester) async {
    final status = ZhidieBridgeStatus.fromJson({
      'on': false,
      'background_tasks': [
        {
          'id': 'render',
          'name': 'Blender 渲染',
          'command': 'blender -b test.blend',
          'status': 'running',
          'elapsed_secs': 3661,
        },
        {
          'id': 'simulation',
          'name': 'MATLAB 仿真',
          'command': 'matlab -batch simulate',
          'status': 'timed_out',
          'elapsed_secs': 86400,
        },
      ],
    });
    final stopped = <String>[];
    await tester.pumpWidget(MaterialApp(home: Scaffold(
      body: ZhidieBackgroundTasksView(
        tasks: status.backgroundTasks, onStop: stopped.add, onAudit: () {},
      ),
    )));

    expect(find.text('后台任务'), findsOneWidget);
    expect(find.text('Blender 渲染'), findsOneWidget);
    expect(find.text('blender -b test.blend'), findsOneWidget);
    expect(find.text('运行中 · 已运行 1 小时 1 分钟 1 秒'), findsOneWidget);
    expect(find.text('超时 · 已运行 24 小时 0 分钟 0 秒'), findsOneWidget);
    expect(find.widgetWithText(TextButton, '停止'), findsOneWidget);
    await tester.tap(find.widgetWithText(TextButton, '停止'));
    expect(stopped, ['render']);
  });

  testWidgets('starting in the background warns about the lifetime and requires one approval',
      (tester) async {
    String? decision;
    await tester.pumpWidget(MaterialApp(home: Builder(builder: (context) {
      return TextButton(
        onPressed: () async {
          decision = await showDialog<String>(context: context, builder: (_) {
            return const ZhidieBridgeApprovalDialog(
              request: ZhidieBridgeRequest(1, 'start_background', 'blender -b', 0),
            );
          });
        },
        child: const Text('打开审批'),
      );
    })));
    await tester.tap(find.text('打开审批'));
    await tester.pumpAndSettle();

    expect(find.text('启动后台任务'), findsOneWidget);
    expect(find.text('这条命令会在后台一直运行，不受 10 分钟限制，'
        '直到它自己结束、被停止，或最长 24 小时'), findsOneWidget);
    expect(find.text('这 10 分钟内同类都允许'), findsNothing);
    await tester.tap(find.widgetWithText(FilledButton, '允许'));
    await tester.pumpAndSettle();
    expect(decision, 'allow');
  });

  testWidgets('an admin install says so and cannot be allowed for 10 minutes',
      (tester) async {
    await tester.pumpWidget(MaterialApp(home: Builder(builder: (context) {
      return TextButton(
        onPressed: () => showDialog<String>(context: context, builder: (_) {
          return const ZhidieBridgeApprovalDialog(
            request: ZhidieBridgeRequest(2, 'run_command',
                'Start-Process setup.exe -Verb RunAs -Wait', 0,
                installs: true, elevates: true),
          );
        }),
        child: const Text('打开审批'),
      );
    })));
    await tester.tap(find.text('打开审批'));
    await tester.pumpAndSettle();

    expect(find.textContaining('会在你的电脑上安装软件'), findsOneWidget);
    expect(find.textContaining('Windows 一般还会弹出管理员确认'), findsOneWidget);
    expect(find.text('这 10 分钟内同类都允许'), findsNothing);
    expect(find.widgetWithText(FilledButton, '拒绝'), findsOneWidget);
  });
}

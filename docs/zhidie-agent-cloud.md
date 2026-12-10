# 知迭智能体云电脑服务对接约定 v2 · 第 2 节补充

安装器完成安装或升级后，在 64 位注册表视图的 `HKLM\SOFTWARE\Zhidie\AgentCloud` 下写入 `REG_SZ` 值 `Version`。值使用 `主版本.次版本.修订版本`，例如 `1.0.0`，并与签名清单的 `version` 一致。卸载成功后删除该值。

Windows 被控端从该值读取已装版本，通过心跳上报 `agent_version`。该值缺失时上报空字符串。

被控端将钥匙保存到 `<ZhidieHost 安装目录>\agent\device-key.json`。标准安装的 `ZhidieHost.exe` 位于 `C:\Program Files\ZhidieHost`，对应钥匙路径为 `C:\Program Files\ZhidieHost\agent\device-key.json`。实际安装目录取正在运行的 `ZhidieHost.exe` 的父目录（`current_exe().parent()`）。`agent` 子目录由 SYSTEM 创建，拒绝重解析点。

被控端每次以 SYSTEM 成功写入钥匙文件后，将文件的绝对路径写入 64 位注册表视图 `HKLM\SOFTWARE\Zhidie\AgentCloud` 下的 `REG_SZ` 值 `KeyFile`。卸载或删除钥匙时删除该值。配套云电脑服务优先读取 `KeyFile`，该值缺失时使用 `%ProgramFiles%\ZhidieHost\agent\device-key.json`。

Windows 被控端在 `agent_version` 和 `agent_install` 旁上报 `agent_key_version` 和 `agent_key_lease`，分别取自本地钥匙文件的 `version` 和 `lease`。文件缺失时分别上报 `0` 和空字符串。平台发现钥匙状态不一致时可在心跳响应中返回 `"agent_key":"refresh"`，被控端按现有流程重取钥匙。

## 换租回执

Windows 被控端收到 `agent_handover: "ack"` 后检查所有有用户的会话，包括已断开的会话。所有登录时间严格晚于 `handover_since`，或当前没有用户会话时，通过换密回执使用的设备鉴权向 `/zhidie/agent/handover-ack` 提交 `id`、`token` 和响应中的 `privacy_lease`、`handover_since`。会话时间无法核实时保留门闩，回执失败等下次心跳。磁盘钥匙租约摘要不匹配时删除文件和 `KeyFile`，卸载前再次核对租约代次。

## 注销 Windows 并重新登录

SYSTEM 被控端心跳声明 `relogon_capable: true`，接收 `relogon.job` 并上报 `relogon.{job,state,error}`。任务保存在 64 位 `HKLM\SOFTWARE\ZhidieHostRelogon`。Windows 服务只执行心跳已上报 `running` 且平台仍下发的任务，本机有有效租约时直接上报失败。服务注销所有有用户的会话，按 Winlogon 配置和控制台账号的空密码探测决定是否重启。服务在重启前保存阶段，最多等 5 分钟判断登录结果。心跳收到的任务 ID 改变或消失后停止回报旧任务。

## 已知限制

- Linux 接入码出现在服务器进程参数中。接入码只能使用一次，1 小时内有效。服务器只能被客户访问，无法主动访问客户设备。
- Linux 接入脚本由 `curl | sh` 通过 HTTPS 下载，未另设信任根。
- Windows 桌面会话切换时，安装器可能脱离父进程监督。云端智能体没有钥匙时无法工作。
- 首次安装被撤回时，终止安装器可能留下程序或计划任务。遗留的半安装在没有钥匙时无法工作。

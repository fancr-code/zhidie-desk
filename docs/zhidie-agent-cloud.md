# 知迭智能体云电脑服务对接约定 v2 · 第 2 节补充

安装器完成安装或升级后，在 64 位注册表视图的 `HKLM\SOFTWARE\Zhidie\AgentCloud` 下写入 `REG_SZ` 值 `Version`。值使用 `主版本.次版本.修订版本`，例如 `1.0.0`，并与签名清单的 `version` 一致。卸载成功后删除该值。

Windows 被控端从该值读取已装版本，通过心跳上报 `agent_version`。该值缺失时上报空字符串。

被控端将钥匙保存到 `<ZhidieHost 安装目录>\agent\device-key.json`。标准安装的 `ZhidieHost.exe` 位于 `C:\Program Files\ZhidieHost`，对应钥匙路径为 `C:\Program Files\ZhidieHost\agent\device-key.json`。实际安装目录取正在运行的 `ZhidieHost.exe` 的父目录（`current_exe().parent()`）。`agent` 子目录由 SYSTEM 创建，拒绝重解析点。

被控端每次以 SYSTEM 成功写入钥匙文件后，将文件的绝对路径写入 64 位注册表视图 `HKLM\SOFTWARE\Zhidie\AgentCloud` 下的 `REG_SZ` 值 `KeyFile`。卸载或删除钥匙时删除该值。配套云电脑服务优先读取 `KeyFile`，该值缺失时使用 `%ProgramFiles%\ZhidieHost\agent\device-key.json`。

Windows 被控端在 `agent_version` 和 `agent_install` 旁上报 `agent_key_version` 和 `agent_key_lease`，分别取自本地钥匙文件的 `version` 和 `lease`。文件缺失时分别上报 `0` 和空字符串。平台发现钥匙状态不一致时可在心跳响应中返回 `"agent_key":"refresh"`，被控端按现有流程重取钥匙。

## 已知限制

- Linux 接入码出现在服务器进程参数中。接入码只能使用一次，1 小时内有效。服务器只能被客户访问，无法主动访问客户设备。
- Linux 接入脚本由 `curl | sh` 通过 HTTPS 下载，未另设信任根。
- Windows 桌面会话切换时，安装器可能脱离父进程监督。云端智能体没有钥匙时无法工作。
- 换租后，前租客的远程访问已撤销。若前租客仍登录同一 Windows 桌面账号，可能读到新租约的钥匙。
- 首次安装被撤回时，终止安装器可能留下程序或计划任务。遗留的半安装在没有钥匙时无法工作。

# 知迭智能体云电脑服务对接约定 v2 · 第 2 节补充

安装器完成安装或升级后，在 64 位注册表视图的 `HKLM\SOFTWARE\Zhidie\AgentCloud` 下写入 `REG_SZ` 值 `Version`。值使用 `主版本.次版本.修订版本`，例如 `1.0.0`，并与签名清单的 `version` 一致。卸载成功后删除该值。

Windows 被控端从该值读取已装版本，通过心跳上报 `agent_version`。该值缺失时上报空字符串。

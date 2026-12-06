# 知迭云电脑客户端

本仓库是 [RustDesk](https://github.com/rustdesk/rustdesk) 的分支，按 AGPL-3.0 公开全部修改后的源码。
默认分支 `zhidie` 是我们的版本，`master` 保持与官方一致。

## 我们改了什么

| 位置 | 内容 |
|---|---|
| `src/zhidie.rs`、`res/zhidie/brand.json` | 内置服务器地址、Key、API 地址，临时密码和固定密码同时可用，隐藏服务器设置 |
| `flutter/lib/zhidie/` | 登录页、我的云电脑卡片、品牌配色、远控自动匹配分辨率 |
| `res/zhidie/icon.svg`、`res/zhidie/icons/` | 产品图标（方案 9 迭嶂），改完 SVG 后运行 `python -I res/zhidie/make_icons.py` |
| `res/zhidie/apply_brand.py` | 编译前替换图标和 Windows 版本信息，不提交到源码，减少与官方的冲突 |
| `.github/workflows/zhidie-build.yml` | Windows x64 编译；推送到 `zhidie` 分支出测试包，推送 `zhidie-*` 标签发布正式版 |
| `.github/workflows/zhidie-sync.yml` | 每周一检查官方新版本，自动合并并开 PR，有冲突时开 issue |

官方代码里只加了几行接入点（`src/common.rs`、`src/lib.rs` 和少量 Flutter 文件），其余都在新文件里。

## 到期联动约定

云电脑卡片来自登录账号的地址簿。租赁系统通过 rustdesk-api 管理接口给设备打标签：

- `到期:YYYY-MM-DD`：卡片显示到期日，3 天内变橙色，过期后自动不可连接；
- `已到期`：立即不可连接。

## 两个安装包

- `ZhidieDesk-*.exe`（知迭云电脑）：给客户。登录后显示分配的云电脑，也能当普通被控端用，不会联系平台。
- `ZhidieHost-*.exe`（知迭云电脑被控端）：装在平台的云电脑上。只能被控，界面上有“绑定到云电脑平台”，
  员工用 `zhidie new-code` 生成的绑定码绑定后，平台下发直连地址并管理密码。CI 用 `apply_brand.py --host` 构建。
  已安装并绑定的 Windows 被控端可打开右上角「设置」→「常规」→「软件更新」，点击「检查更新」查询正式版。
  确认「立即更新」后，被控服务会重启，远程连接会短暂中断。平台仍会通过心跳定时检查并按灰度规则升级。

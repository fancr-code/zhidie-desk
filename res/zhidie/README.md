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
| `.github/workflows/zhidie-build.yml` | Windows 编译：客户端出 x64，云电脑被控端只出 arm64；推送到 `zhidie` 分支出测试包，推送 `zhidie-*` 标签发布正式版 |
| `.github/workflows/zhidie-sync.yml` | 每周一检查官方新版本，自动合并并开 PR，有冲突时开 issue |

官方代码里只加了几行接入点（`src/common.rs`、`src/lib.rs` 和少量 Flutter 文件），其余都在新文件里。

## 到期联动约定

云电脑卡片来自登录账号的地址簿。租赁系统通过 rustdesk-api 管理接口给设备打标签：

- `到期:YYYY-MM-DD`：卡片显示到期日，3 天内变橙色，过期后自动不可连接；
- `已到期`：立即不可连接。

## 两个安装包

- `ZhidieDesk-*.exe`（知迭云电脑）：给客户。登录后显示分配的云电脑，也能当普通被控端用，不会联系平台。
  必须安装才能用：双击下载的安装包总是打开安装界面（文件被浏览器改名成「… (1).exe」也一样），装过旧版时默认装回原目录、覆盖安装；
  安装界面不再提供「不安装直接运行」。只有已安装的那个程序会正常打开。命令行加 `--noinstall` 仍可免安装运行，只留给排查问题用
  （本机没装过时界面顶部有「免安装运行中」横幅，软件更新只把新安装包存到下载文件夹；本机已装过时没有横幅，确认更新会升级已安装的那份）。
  旧的免安装版窗口还开着时双击新包，外壳改解压到 `%LOCALAPPDATA%\zhidiedesk-<包时间戳>`，照样进安装界面；
  点「同意并安装」后结束旧进程并删掉 `%LOCALAPPDATA%` 下旧的免安装解压目录（只删带外壳标记 meta.toml 和主程序的），取消安装则旧窗口不动。
- `ZhidieHost-*-arm64-install.exe`（知迭云电脑被控端，只有 ARM64 版）：装在平台的云电脑上。只能被控，界面上有“绑定到云电脑平台”，
  员工用 `zhidie new-code` 生成的绑定码绑定后，平台下发直连地址并管理密码。CI 用 `apply_brand.py --host` 构建。
  已安装并绑定的 Windows 被控端可打开右上角「设置」→「常规」→「软件更新」，点击「检查更新」查询正式版。
  确认「立即更新」后，被控服务会重启，远程连接会短暂中断。平台仍会通过心跳定时检查并按灰度规则升级。

## Windows 客户端更新与托盘

- 测试通道分别获取并验签正式版和测试版清单，选构建号较高的一份。一路失败时仍使用另一路已验签的清单。两路都返回 HTTP 404 表示均未发布，一路失败、另一路返回 404 则检查失败。只提示比当前构建新且未跳过的版本。
- 自动检查失败时仅记限频日志，保留上次已验签的版本，未跳过的仍可安装。手动检查（包括加入正在进行的自动检查）失败时返回 `state="failed"` 和 `failed_op="check"`，需重新检查后才能安装。下载、校验或安装交接失败时 `failed_op="install"`，可重试安装。其余情况为空串。
- 下载中途退出时，Windows 关闭文件句柄并删除本次下载的半包。客户端不会扫描临时目录删除旧文件。安装外壳无法启动或返回非零退出码时，客户端显示失败原因，可直接重试。
- 安装外壳成功返回后，如果旧客户端在两分钟内仍未关闭，会提示等待超时。重试时会检查当前会话中从本用户解压目录启动的同名进程。安装程序仍在运行或无法确认是否退出时，暂不重试。
- 关闭最后一个窗口时，如果托盘图标未能启动，客户端会恢复主窗口。地址列表过长时可用滚轮浏览，底部的「检查更新」和「退出知迭」保持可见。

## Windows on ARM（云电脑）

所有云电脑都是 Apple Silicon Mac 上 Parallels 里的 Windows 11 ARM 虚拟机。被控端从这个版本起只出原生
ARM64 包 `ZhidieHost-<版本>-arm64-install.exe`，不再出 x64 被控端；客户端仍只出 x64（`ZhidieDesk-<版本>.exe`）。
被控端 ARM64 包不带 hwcodec（虚拟机没有硬件编码器，只会多一个探测进程）和 usbmmidd 虚拟显示驱动
（x64 内核驱动在 ARM 上无法加载）；虚拟局域网组件同样是 ARM64 版。

- 新装云电脑：装 ARM64 被控端包。
- 已装 x64 被控端的云电脑：旧版不上报 CPU 架构，平台按 ARM 处理，发布 ARM64 包后它们照常按灰度收到并换成原生版。
  新版被控端会在心跳里上报 `arch`（运行的构建）和 `machine`（真实 CPU）；只有明确上报 `machine: x64` 的设备才会收 x64 包。
- 发布：签名和平台命令都加 `--arch arm64`
  （`sign_host_update.py --arch arm64`、`publish-host --arch arm64 --channel test`、`promote-host --arch arm64`），
  详见私有仓库 fancr-code/zhidie-platform 的 `platform/ADMIN_API.md`。

知迭平台、下载站和中继 ID 同步脚本只在我们自己的服务器上运行，不随程序分发，
2026-12-09 起放在私有仓库 fancr-code/zhidie-platform，不再提交到本仓库。
本机的 `res/zhidie/platform`、`res/zhidie/site` 是指向私有仓库检出目录的目录联接，已加入 `.gitignore`。

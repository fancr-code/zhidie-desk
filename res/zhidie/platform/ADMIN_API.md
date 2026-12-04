# 知迭平台 ⇄ 云电脑客服台 联动接口（平台已实现）

状态：2026-12-04，平台管理接口、租期自动到期、客户调试开关、被控端本地截止、会话统计、平台升级通道和 Mac 宿主机监控的平台协议已实现。
客服台联动和 Flutter 界面由各自会话实现；本文不表示已经部署。

## 1. 分工

- 客服台（`E:\claude\cloudpc-cs`，`/opt/cloudpc-cs`，用户 `cloudpc`）是订单的唯一来源，
  算出每台云电脑「应该是什么状态」，再推给平台。
- 知迭平台（本目录 `zhidie_platform.py`，`/opt/zhidie-platform`）只执行：地址簿分配/置灰/移除、
  换密码、虚拟局域网进出、rustdesk-api 账号管理。平台不保存订单。
- UU 远程保留为备用，平台不管 UU。

## 2. 对应关系

| 客服台 | 平台 |
|---|---|
| `vms.zd_id`（新增列） | `devices.id`（RustDesk 设备 ID） |
| `customers.zd_user`（新增列） | rustdesk-api 用户名 = `devices.customer` |
| 绑定码的 `ref` = `vm:<vms.id>` | `codes.ref`、`devices.ref`（新增列） |

一个客户账号可以挂多台云电脑。账号默认命名 `kh<客户编号>`，客服可改。

## 3. 鉴权与网络

- 路由前缀 `/zhidie/admin/`，只接受 socket `client_address` 为 `127.0.0.1` 或 `::1` 的请求
  （经 HK 入口来的请求源地址是 10.66.0.2，一律 403）。
  不信任 `CF-Connecting-IP` / `X-Forwarded-For` 来判定管理权限。
- 另需请求头 `Authorization: Bearer <令牌>`；令牌在 `/etc/zhidie/platform-admin.token`，
  `root:cloudpc 0640`。比较用 `hmac.compare_digest`。
  令牌文件不存在、不可读或为空，一律 503；来源或令牌错误为 403。
- r1 的 Caddy 拦截规则属于部署工作，本次没有改动 Caddyfile。
- 请求/响应都是 JSON（UTF-8），安装包下载成功时为二进制流，4.2.1 中继白名单成功时为纯文本。成功 `200 {...}`；失败 `4xx/5xx {"error": "中文说明"}`。
- 设备目标状态、改名、解绑和相同调试设置幂等，不重复触发换密码。
  绑定码生成、密码重置每次产生新值；创建已有账号返回 409。

## 4. 接口

### 4.1 生成绑定码
`POST /zhidie/admin/codes`
```json
{"ref": "vm:123", "uses": 1, "hours": 24}
→ {"code": "1A2B-3C4D-5E6F", "expires": 1764900000}
```
设备用这个码 enroll 后，`devices.ref` 记为该码的 `ref`，客服台据此自动关联 `vms.zd_id`。
同一台设备重新绑定（重装）时 ref 以新码为准。

### 4.2 设备列表（含状态）
`GET /zhidie/admin/devices`
```json
→ {"now": 1764900000, "devices": [{
    "id": "49124750", "name": "新加坡4 win3", "hostname": "...", "ref": "vm:123",
    "online": true, "last_seen": 1764899800, "last_ip": "...", "enrolled": 1764800000,
    "customer": "kh1023", "expire": "2026-12-31",      // expire: "" | "YYYY-MM-DD" | "expired"
    "state": "assigned",                                 // free | assigned | expired | revoked
    "lease_until": 1798732800,
    "rotate_pending": false, "kick_pending": false,
    "support": {"allow": true, "has_debug": false},
    "metrics": {"active_sessions": 1},
    "metrics_at": 1764899800, "build": 42, "update_build": 43,
    "os": "windows", "hostmon_state": "", "hostmon_set": false,
    "lan": {"online": true, "ip": "100.88.0.5"}          // 没进局域网时为 null
}]}
```
在线 = 15 分钟内有心跳（与 CLI `devices` 一致）。
不返回设备 token、连接 hash、salt 或调试 h1。Headscale 暂时不可达时列表仍可用，`lan` 为 null。
`metrics_at` 是平台收到最近有效指标的 epoch 秒，未上报时为 0，`metrics` 为 `{}`；
离线设备保留最近数据，客服台应结合时间显示是否过时。`build` 是最近有效上报的构建号，缺省 0。
`update_build` 是较新的已发布目标构建号（用于显示「待升级」），无待升级、设备已解绑或 `os == "macos"` 时为 0。
`os` 为最近心跳的 `windows` 或 `macos`，旧设备默认 `windows`；`hostmon_state` 是最近有效监控状态（最多 120 字符），
未上报时为空；`hostmon_set` 为布尔值，表示平台当前是否存有监控配置。列表不返回监控配置正文或 SHA。

### 4.2.1 中继设备白名单（第十版）
`GET /zhidie/relay-ids`，供 r1 定时器每 60 秒经 WireGuard 拉取
`http://10.66.0.1:21120/zhidie/relay-ids`，用于 hbbs 仅向平台绑定设备提供中继。
本路由不在 `/zhidie/admin/` 下，不受管理接口的回环来源限制。

- 只要携带 `X-Forwarded-For` 或 `CF-Connecting-IP`（含空值），返回与未知路由相同的 `404 {"error":"not found"}`，先于令牌校验；公网 Caddy/Cloudflare 流量不可访问。
- 请求头须为 `Authorization: Bearer <令牌>`。专用令牌从 `RELAY_TOKEN_FILE`（`/etc/zhidie/relay-ids.token`）读取并去除首尾空白，用 `hmac.compare_digest` 比较；文件缺失、为空或不可读返回 503，令牌错误或缺失返回 401。
- 成功返回 `200`、`Content-Type: text/plain; charset=utf-8`，每行一个 RustDesk 设备 ID，按 ID 排序且每行以换行结尾；无设备时正文为空，仍返回 200。
- 包含所有 `revoked = 0` 的已绑定设备，不按租期、客户或 `ref` 筛选，空闲、过期、`vm:` 和 `host:` 均包含；已解绑设备排除。
  数据在 `STATE_LOCK` 内从本地数据库读取，不调用 Headscale 或 rustdesk-api。

### 4.3 设定设备的目标状态（核心）
`POST /zhidie/admin/device/state`
```json
{"id": "49124750", "state": "assigned", "customer": "kh1023", "expire": "2026-12-31", "until": 1798732800}
{"id": "49124750", "state": "expired",  "customer": "kh1023"}
{"id": "49124750", "state": "free"}
→ {"ok": true, "changed": true, "device": {...同 4.2 的一项...}}
```
语义（平台按当前状态做最少的动作）：
- `assigned`：等同 CLI `assign <id> <customer> --expire <expire> --until <until>`。换了客户时旧客户地址簿移除、
  退出局域网、设置 rotate+kick；从 `expired` 恢复时地址簿标签改回 `到期:<expire>` 并写回当前密码 hash
  （置灰期间已换过密码，客户保存的旧密码不需要，地址簿里的 hash 就是新的）。
- `expired`：等同 CLI `expire`（客户行置灰 `已到期`、清 hash、退出局域网、设置 rotate+kick）。已是 expired 则不重复换密码。
- `free`：等同 CLI `release`（客户行移除、退出局域网、设置 rotate+kick）。已是 free 则不重复换密码。
- `expire` 是最后可用日（客户端按此日之后置灰）。客服台传订单的 `end_date`。
- 设备不存在 → 404；客户账号不存在 → 400。
- `until` 为必填的非负有限 epoch 秒数，0 表示无截止。`expire` 可为空，否则须为 YYYY-MM-DD。
  CLI 不传 `--until` 时，默认 `--expire` 次日 00:00（UTC+8）；两个参数都不传则无截止。
  客服台的宽限小时由客服台计算到 `until`。平台每 30 秒检查已过期租约。
- 更换客户、到期和收回重置为允许调试并清除调试 h1。待轮换时暂不发布旧 hash，收到 rotated 后再写新 hash。
- `expired` 可带 customer 校验当前归属，不一致返回 409；已解绑设备不能再设置状态（409），须重新绑定。

### 4.4 改设备显示名
`POST /zhidie/admin/device/rename` `{"id": "...", "name": "..."}` → `{"ok": true}`
（同步改地址簿里的 alias。）

### 4.5 解除绑定
`POST /zhidie/admin/device/revoke` `{"id": "..."}` → `{"ok": true}`
设备置 `revoked`（心跳时客户端收到 revoked 后停用托管），并按 `free` 处理地址簿和局域网。
员工地址簿行也删除；被控端先换密码、断开会话并确认，再清理托管配置。
平台同时清空 `hostmon`、`hostmon_sha` 和 `hostmon_state`。
虚拟机报废、换系统重装前用。

### 4.6 客户账号
- `POST /zhidie/admin/users` `{"username": "kh1023", "note": "客服台客户#1023"}`
  → `{"username": "kh1023", "password": "随机 10 位", "created": true}`；已存在 → `409`。
- `POST /zhidie/admin/users/reset` `{"username": "kh1023"}` → `{"password": "..."}`
- `GET /zhidie/admin/users?username=kh1023` → `{"exists": true, "devices": ["49124750"]}`

初始/重置密码只在响应里出现一次，平台和客服台都不保存明文。
平台通过 rustdesk-api v2.7 管理接口（`zhidie-ops` 账号）：先
`POST /admin/user/create {username,nickname,group_id,status:1,remark}`（无 password 字段），再
`POST /admin/user/changePwd {id,password}`。`RDAPI_CUSTOMER_GROUP_ID` 取 ops env，默认 1。
随机密码固定 10 个字符，排除易混淆字符；不存在的账号重置返回 400。

### 4.7 虚拟局域网（只读）
`GET /zhidie/admin/lan` → `{"nodes": [{"user": "kh1023", "name": "zd-49124750", "ip": "100.88.0.5", "online": true}]}`

### 4.8 宿主机监控配置

`POST /zhidie/admin/device/hostmon`，沿用 §3 的本机 socket 地址和 Bearer 鉴权。

```json
{"id": "49124750", "hostmon": {
    "v": 10,
    "agent": "<agent.sh 全文>",
    "config": "URL=...\nHOST_ID=...\nHOST_NAME=...\n",
    "headers": "X-Monitor-Token: ...\nCF-Access-Client-Id: ...\nCF-Access-Client-Secret: ...\n"
}}
→ {"ok": true}
```

设备不存在返回 404；`devices.ref` 不以区分大小写的 `host:` 开头返回 409（含清除操作）。
`hostmon` 必填，可为对象或 `null`；对象的 `v` 必须为整数（不接受布尔），其它三个字段必须为有效 UTF-8 字符串。
按 UTF-8 字节计，`agent` 最大 256 KiB，`config` 和 `headers` 各最大 8 KiB；类型、缺字段或超限返回 400。
仅此路由的 JSON 请求体上限为 2 MiB，以容纳 JSON 转义，其它路由保持 8192 字节。
平台逐字保留三个字符串，不解析脚本、配置或请求头，也不记录监控载荷日志。

平台自动迁移添加 `devices.os`（默认 `windows`）、`hostmon`（JSON 文本）、`hostmon_sha`、`hostmon_state`（后三者默认空字符串）。
SHA 为 UTF-8 编码的 `agent + "\0" + config + "\0" + headers` 的 SHA256 十六进制摘要，不含 `v`。
传 `{"id":"49124750","hostmon":null}` 清空配置和 SHA，下次心跳要求卸载；状态保留到下一次有效状态上报。
设备 revoke 或重新绑定为非 `host:` ref 时，配置、SHA 和状态全部清空。

## 5. 客服台侧（约定，未实现）

- 新增列：`vms.zd_id`、`customers.zd_user`、`orders.uu_given`（给过 UU 备用码则为 1）。
- 目标状态计算（每台有 `zd_id` 的虚拟机）：
  - 有 `status='active'` 的订单，且客户有 `zd_user`：
    今天 ≤ `end_date`（+宽限）→ `assigned`；否则 → `expired`。
  - 其它（无订单、回收、终止、升级换走、暂停、报废）→ `free`。
  - 试用：第一版继续走 UU，不碰平台（按 `free` 处理）。
- 对账：后台每 60 秒拉一次 4.2，和目标状态不同的调 4.3；订单动作提交后立即触发一次。
  平台不可达不影响开单，客服台标「远控同步中」，日志记每次同步结果。
- 回收/终止/换机：`uu_given=1` 才要求填新的 UU 长期密码；否则知迭密码由平台自动换。
- 在租设备知迭离线超过 15 分钟 → 客服台提示改用 UU 备用。

## 6. 客服调试开关（已实现）

开关位于云电脑内的 ZhidieHost 窗口，使用下方被控端接口。现有客户 Bearer 接口保留兼容。

### 6.1 客户 Bearer 接口

`POST /zhidie/support`，使用 rustdesk-api 登录令牌 `Authorization: Bearer <token>`：

```json
{"id": "49124750"}
→ {"allow": true, "has_debug": false}
{"id": "49124750", "allow": false, "debug_password": "客户设置的密码"}
→ {"allow": false, "has_debug": true}
{"id": "49124750", "allow": true}
→ {"allow": true, "has_debug": false}
```

仅当前客户且租期有效可查询/设置（未登录 401，归属或租期无效 403）。
`allow` 必须为 JSON 布尔值；关闭必须提供 6–32 字符密码（400），尚无设备 salt 时返回 409。
只保存 `base64(sha256(debug_password + salt))`，从不保存明文；salt 改变后清掉旧 h1，客户需重新设置。
重新绑定保留当前客户的调试开关和租期，不因重装自动开放员工访问。
默认允许。关闭或更改调试密码只设置 rotate，不新增 kick：员工缓存的旧 hash 在换密后失效，已有会话继续。
保留其它操作已设置的 kick；重新允许清 h1 并恢复员工行当前 hash。相同设置重复提交不再触发换密。

员工用户名取 `/etc/zhidie/rdapi-ops.env` 的 `RDAPI_STAFF_USER`，默认 `zhidie-staff`。
该用户不存在则静默跳过，不自动建号。地址簿包含全部未解绑设备，随绑定、轮换、状态和调试设置同步：
允许调试/未分配时写当前 hash，关闭时清空；客户行只在租期内写 hash，到期后始终保持清空。

### 6.2 被控端设备凭证接口

`POST /zhidie/support/host`，使用请求体中的设备凭证，不需要客户 Bearer：

```json
{"id":"49124750","token":"设备凭证","allow":false,"debug_h1":"<32字节h1的标准Base64>"}
→ {"allow":false,"has_debug":true}
{"id":"49124750","token":"设备凭证","allow":true}
→ {"allow":true,"has_debug":false}
```

必须是已绑定且租期有效的设备；凭证无效、已解绑、未分配或租期无效返回 403。
`allow` 必填且必须为 JSON 布尔值。关闭时 `debug_h1` 必填，严格校验标准 Base64 且解码后正好 32 字节，
格式错误返回 400；尚无设备 salt 返回 409。开启时清除 h1，忽略可选的 `debug_h1`。
被控端自行校验密码为 6–32 个 Unicode 字符，计算 `base64(sha256(password + salt))`，
仅传 h1；新接口不接收明文密码，明文不存储、不记录日志。

与客户接口使用同一状态：关闭或更换 h1 时置 rotate，重复相同设置不再次轮换；不新增 kick，
保留其它操作已设置的 kick。同步员工地址簿并保留原有到期、收回、换客户及盐变化的重置规则。
数据库状态修改在锁内，地址簿网络同步在锁外。心跳继续返回 `support:{allow,debug_h1}`；
`lease_left != 0` 表示当前租期有效（-1 为无截止租约）。

### 6.3 ZhidieHost FFI

- `main_zhidie_support_get() -> String`：返回本地 JSON `{"bound":true,"lease_active":true,"allow":false,"has_debug":true}`。
  不请求平台。仅 host build 可以显示为已绑定；`lease_active` 来自最近心跳，并受本地截止时间限制。
- `main_zhidie_support_set(allow: bool, debug_password: String) -> String`：仅 host build 且已绑定可用，
  成功返回空字符串，失败返回中文错误。关闭时需要 6–32 字符密码；开启时忽略密码并清除 h1。
  使用与登录挑战 `self.hash.salt` 相同的 `Config::get_effective_permanent_password_salt()` 计算 h1，
  经 `post_json` 调用设备接口；成功后通过 `ui_interface::set_option` 写入本地 h1 和开关，立即作用于服务进程。

Rust 对应 `zhidie_managed::support_get/support_set`。心跳将 `support.allow` 保存为
`zhidie-support-allow`（关闭为 `N`，开启为空），租期状态保存为 `zhidie-lease-active`（`Y`/`N`）。
到期清除租期有效标记与 h1，解绑同时清除开关和租期标记。FFI bridge 由 CI codegen 生成，本次不改 Flutter 文件。

## 7. 被控端协议与本地截止（已实现）

- `POST /zhidie/heartbeat {id,token,salt,metrics,build,os?,hostmon?}`，salt 使用登录挑战的有效固定密码 salt。
  响应保留 `rotate,revoked,hosts,lan`，新增 `lease_left,kick,next,support:{allow,debug_h1}`。
  数据库更新和响应状态快照在锁内完成，Headscale LAN 调用在锁外执行，不阻塞其它路由获取全局状态锁。
- `lease_left`：未分配/已到期/已解绑为 0；有效租约无截止为 -1；否则为剩余秒数。
  `next` 当前为 60，被控端夹紧到 30–600 秒，字段缺失默认 300。
- `POST /zhidie/rotated {id,token,hash}` 保存新 hash 并清 rotate+kick；
  `POST /zhidie/kicked {id,token}` 只清 kick（兼容无需换密码的被控端）。以上均使用设备凭证。
- ZhidieHost 普通 rotate 只换密码并报 rotated，保留连接和 recent-session 缓存。
  仅 kick、revoked 或本地截止到期时断开全部入站会话并清 recent-session 缓存；收到 kick 仍换密码并报 rotated；
  当前 host 总是换密码，因此使用 rotated 确认即可。
  保留 `CLIENT_SERVER.close_connections()` 调用，另向 `AUTHED_CONNS` 的现有通道发送 Close：
  入站连接实际由 rendezvous server 创建，单独关闭 CLIENT_SERVER 不足以踢掉入站会话。
- 本地持久化 `zhidie-lease-deadline`，独立线程每 5 秒检查，断网和重启后仍生效。
  到期后清调试 h1、换密码、断开并清缓存，清截止值，等待续租。
  无截止租约清本地截止；重复的零余额不重复创建已处理的截止。
- 到期检查线程不做网络 I/O；待上报 hash 持久化，由后续心跳发送 rotated 并在成功后清除，
  避免离线请求阻塞 5 秒检查。仅 host build 且已绑定时启用；调试 h1 也受此条件限制。

验证：`python -m unittest res/zhidie/platform/test_zhidie_platform.py -v`；
`python -m py_compile res/zhidie/platform/zhidie_platform.py`。Rust 需由 CI 编译验证。

Mac 宿主机可增加 `"os":"macos","hostmon":{"sha":"<已安装 SHA 或空字符串>","state":"ok|error:原因|none"}`。
每次心跳保存 `os`，只接受 `windows`/`macos`，省略或其它值按 `windows`；`state` 为字符串才更新，
超过 120 字符截断，省略或其它类型保留旧状态。仅 `ref` 以 `host:` 开头的设备收到 `hostmon`：

- 有配置且 SHA 相同：`{"hostmon":{"sha":"..."}}`。
- 有配置且 SHA 不同（含省略或空 SHA）：`{"hostmon":{"sha":"...","v":10,"agent":"...","config":"...","headers":"..."}}`。
- 从未推送、已清除或设备已解绑：`{"hostmon":{"remove":true}}`，由被控端卸载自己安装的监控。

非 `host:` 设备的响应不带 `hostmon`。平台不记录 agent/config/headers；macOS 心跳不返回 `update`。
这里只实现平台侧传输和存储，被控端安装/卸载由对应 Mac 会话实现。

## 8. 云电脑会话统计（已实现）

仅 ZhidieHost 已绑定设备随心跳上报 `metrics.active_sessions`，即 `AUTHED_CONNS` 入站已认证会话数，
字段见 4.2。另保留顶层 `build`。不采集 CPU、内存、磁盘、运行时长、进程列表、窗口标题、文件或额外的用户身份信息。

平台迁移新增 `devices.metrics`（JSON 文本）、`metrics_at` 和 `build`，只保存最新指标快照。
仅接受 `active_sessions` 数值，忽略其它字段、布尔、字符串、NaN 和无穷；负数夹到 0，
上限 1000000，截为整数。全为无效值或旧客户端省略指标时保留旧指标与时间。
历史指标读取时也仅返回会话数，收到有效会话数后覆盖旧快照。
`build` 仅接受非负整数，上限 2⁶³−1；无效值不覆盖已有构建号。
设备列表的 Headscale 查询、心跳的 LAN 查询和安装包网络传输均在状态锁外执行。

## 9. 平台发布与自动升级（已实现）

服务器 CLI（`zhidie` 为平台脚本的现有入口）：

```sh
zhidie publish-host /path/ZhidieHost-1.4.4-x64-install.exe --build 43 --notes '维护修复'
zhidie update-status
zhidie update-resume
```

`publish-host` 接受非空、最大 400 MiB 的 exe 安装包；`--build` 必须为正整数（最大 2⁶³−1），
并应与该安装包编译时的 `ZHIDIE_BUILD` 一致，`--notes` 可省略（最多 8192 字符）。
第十版默认直接从 sg1 静态站下载，不再让所有主机经过 r1 → WireGuard → Python 传输安装包。
发布参数：

| 参数 | 默认值 / 行为 |
|---|---|
| `--url URL` | `HOST_DL_TEMPLATE`：`https://relay-sg.fancr.top/zhidie/dl/ZhidieHost-<build>.exe` |
| `--canary ID` | 按 ID 排序的首台在线、未解绑、构建号低于目标的 Windows 设备；在线指最近 900 秒内出现；无合格设备或指定设备不合格则拒绝发布 |
| `--batch N` | 5；必须为正整数；金丝雀成功后最多 N 台在途，不包含已完成设备 |
| `--no-upload` | 跳过 SSH 上传，适用于已在静态站准备好文件；仍检查 URL |
| `--skip-url-check` | 警告并跳过 URL 可用性检查；SSH 返回 3（文件已存在）时仍必须检查通过 |

脚本分块复制、计算 SHA256/大小，默认把副本作为 stdin 交给以下命令（参数列表、无 shell、1800 秒超时）：

```sh
ssh -i /etc/zhidie/sg1-dl-upload.key -o BatchMode=yes -o UserKnownHostsFile=/etc/zhidie/sg1-dl-known_hosts -o StrictHostKeyChecking=yes zhidie-dl@43.160.221.131 put ZhidieHost-43.exe
```

key、known_hosts、target 分别为脚本常量 `HOST_DL_KEY`、`HOST_DL_KNOWN_HOSTS`、`HOST_DL_TARGET`。
远端文件不可覆盖，每个 build 使用一个名字；文件名须匹配 `ZhidieHost-[A-Za-z0-9._-]{1,64}.exe`。
退出 0 还必须收到 `ok <name> <size> <sha256>` 且全部与本地一致；3 表示已存在，警告后仅在 URL 检查通过时继续；
2（bad name）、4（size 0 or >400 MB）、255（ssh failed）、其它非零退出、超时或错误回执均中止。
发布前用 HEAD（30 秒超时）确认 URL 为 2xx、无重定向且 Content-Length 与 exe 完全一致；失败不开始灰度。
URL 仅允许 HTTPS，域名为 `fancr.top` 或其子域，无用户信息、显式端口（含 :443）、查询或片段。

本地仍保留 `host-<build>-<sha256>.exe` 供回退下载，旧副本不删除。上传、URL 检查均在状态锁外执行，
成功后原子替换 `/opt/zhidie-platform/updates/host.json`；失败保留旧清单。CLI 与服务通过 `host.lock` 协调状态写入。
清单格式（`rollout.devices` 仅保存已经下发的设备）：

```json
{"build":43,"file":"host-43-<64位摘要>.exe","sha256":"<64位摘要>","size":52345678,"notes":"维护修复","url":"https://relay-sg.fancr.top/zhidie/dl/ZhidieHost-43.exe","rollout":{"phase":"canary","canary":"1001","batch":5,"paused":false,"reason":"","devices":{"1001":{"state":"offered","offered_at":1764899800}}}}
```

`canary` 阶段只向指定金丝雀下发；它心跳上报 `build == 目标构建` 后切换到 `batches`。
后续符合条件的设备在心跳时占用空余名额；已下发但未报告目标构建的设备占据在途名额。
上报目标构建即为 `done` 并释放名额；重复心跳不修改首次 `offered_at`。
任何已下发且未完成的设备，从下发后（或最近一次恢复后）连续 600 秒没有出现，变为 `stalled`，
设置 `paused=true` 并记录设备 ID 与原因；暂停时所有心跳都不再携带升级任务。
心跳处理和状态查询都会检查停滞，后台每 30 秒也检查一次；迟到心跳不能自动解除暂停。
`update-resume` 清除暂停/原因，把 stalled 还原为 offered，记录 `resumed_at` 并给予新的 600 秒观察窗口；
保留首次下发时间和在途名额。设备仍未上线/未升级时不会自动释放名额或跳过金丝雀。

`update-status` 和管理接口 **GET `/zhidie/admin/update`** 返回完全相同的 JSON：上述清单加顶层 `devices` 数组，
每项包含 `id`、`state`（waiting/offered/done/stalled）与 `offered_at`（waiting 或未下发即完成时为 null）。
`rollout` 包含 phase、paused/reason 等状态；管理接口沿用 loopback + Bearer 管理令牌认证。
尚未发布或清单无效时返回 `null`，无效清单记录错误。旧清单缺少 rollout 时仅保留回退下载，不批量下发；需重新发布。

仅本次心跳带有效 `build`、`os != "macos"`、设备未解绑、构建号低于目标且灰度允许下发时，响应增加：

```json
{"update":{"build":43,"sha256":"<64位摘要>","size":52345678,"url":"https://relay-sg.fancr.top/zhidie/dl/ZhidieHost-43.exe"}}
```

主机使用不携带 token、请求体或自定义业务请求头的 GET 下载此 URL，不跟随重定向。
静态下载失败（含状态、流读取、大小或摘要失败）才回退调用 `POST /zhidie/update/download {id,token}`。
POST 保留 5f90b607 的严格 TLS 优先、连接失败时复用心跳缓存 TLS 设置的行为，以及原有大小/SHA256 检查。
回退路由使用设备凭证（错误/缺失 token 或已解绑为 403），无有效发布为 404；
同一平台进程最多一个回退流，其余立即返回 503，主机在下一个六小时尝试窗口重试，不排队等待。
成功响应 `application/octet-stream`，带 `Content-Length`，每次最多读取/发送 64 KiB，
发布和下载均不将整包读入内存。

构建号来自编译时 `option_env!("ZHIDIE_BUILD")`，缺省或无法解析时为 0；
知迭 CI 使用 `github.run_number`。仅 Windows ZhidieHost 已绑定时处理升级：独立线程经 HTTPS
收到 offer 后均匀随机等待 0–600 秒，再下载到独占创建的临时文件，验证大小与 SHA256（主机保留原 2 GiB 上限），等待入站已认证会话归零，
再复用现有 updater 的 Windows exe 安装路径。解绑/重绑后取消等待，临时文件在成功交给安装器或失败后删除。
单个 option `zhidie-update-attempt` 保存 `<build>:<下载截止时间>:<最近尝试时间>`（Unix 秒；未开始尝试为 0），
重启沿用原定时间，不重新随机。兼容 5f90b607 的 `<build>:<尝试时间>`；下载尝试之间至少六小时，
同一时刻仅一项升级任务，失败记录日志。
上游 `api.rustdesk.com` 自动升级保持 `allow-auto-update=N`，本通道不启用上游更新检查。

已知限制：发布恰逢心跳与下载之间切换版本时，大小/摘要不符将干净失败，最多 6 小时后重试；
仍有入站会话时持续等待。空闲检测沿用现有安装流程的检查方式，不阻止检查之后的新连接。
安装器沿用原有日志报告结果，客服台以升级后心跳的 `build` 确认完成。

## 10. 普通客户端自选更新

此通道仅用于 Windows 普通 ZhidieDesk，不改变 ZhidieHost 的托管自动更新。
签名私钥只在用户自己的 PC 上，平台只接收签好的清单；安装包由 dl.fancr.top 提供。

### 发布步骤

1. 在本机运行签名脚本。脚本仅使用 Python `cryptography` 的 Ed25519；未安装时清楚报错，
   可自行执行 `python -m pip install cryptography`，没有 OpenSSL 回退实现。

```powershell
python res/zhidie/platform/sign_client_manifest.py .\ZhidieDesk.exe --version 1.4.5 --build 44 --notes-file .\release-notes.txt --out .\latest.json
```

脚本参数为 `<exe> --version V --build N [--notes TEXT | --notes-file F] [--url URL] [--key PATH] [--out latest.json]`。
`--notes` 与 `--notes-file` 互斥，文本文件使用 UTF-8；说明最多 8192 字符。
默认私钥为 `E:/claude/知迭密钥/client-sign-private.pem`（未加密的 PKCS8 PEM Ed25519），
默认输出为当前目录的 `latest.json`。脚本不生成、复制、上传或打印私钥。
它从 `src/zhidie_update.rs` 解析 `CLIENT_PUBKEY` 常量，比对私钥的原始 32 字节公钥；
不匹配时打印两个**公钥**并拒绝写入，已有清单保持不变。没有公钥环境变量或 CLI 覆盖入口。
默认安装包 URL 为 `https://dl.fancr.top/zhidie/ZhidieDesk-<version>.exe`。
脚本分块计算本地 exe 的 SHA256 和字节大小（非空、最大 2 GiB），签好后原子写入清单。
版本号为 1–64 位字母、数字、点、下划线或连字符，首位须为字母或数字；build 为正整数，
最大 2⁶³−1，须对应目标 exe 编译时的 `ZHIDIE_BUILD`。

2. 仅将安装包上传到下载服务器，远端文件名必须与清单 URL 对应。不要传私钥。

```powershell
scp .\ZhidieDesk.exe root@119.28.138.248:/srv/zhidie-dl/ZhidieDesk-1.4.5.exe
```

这对应 `https://dl.fancr.top/zhidie/ZhidieDesk-1.4.5.exe`。已发布版本文件不应覆盖，
以免已取得旧清单的客户端下载时摘要不符。`--url` 指定其它受允许地址时，须自行放置同一 exe。

3. 将 `latest.json` 传到平台服务器，然后在平台服务器执行：

```sh
zhidie publish-client /tmp/latest.json
```

`publish-client` 只接收一个签名清单文件，验证结构、字段类型/范围、URL 与签名编码，
原子安装到 `/opt/zhidie-platform/updates/client/latest.json`，失败保留旧清单。
它不签名、不加载任何密钥、不复制/提供 exe，也不在服务器验证签名真伪；签名由客户端验证。
平台脚本只需 Python 标准库，无 cryptography 或 OpenSSL 依赖，已移除 `gen-client-key`。

### 清单与公开接口

UTF-8 JSON，最大 64 KiB：

```json
{"data":"{\"build\":44,\"version\":\"1.4.5\",\"sha256\":\"<64位十六进制>\",\"size\":123456789,\"url\":\"https://dl.fancr.top/zhidie/ZhidieDesk-1.4.5.exe\",\"notes\":\"更新说明\",\"published\":1796342400}","sig":"<base64 Ed25519 detached signature>"}
```

`data` 是 JSON 文本字符串；`sig` 是其 UTF-8 原始字节的 64 字节 Ed25519 分离签名的标准 base64，
不预先哈希或重新序列化 data，不是 Ed25519ph。`published` 是非负 epoch 秒。
客户端用 sodiumoxide `crypto::sign::verify_detached` 与 Rust 常量公钥验签。
URL 仅允许 HTTPS、`fancr.top` 或其子域，禁止用户信息、显式端口（含 443）、查询串和片段。

平台仅保留匿名 `GET /zhidie/client/latest.json`：不鉴权、不访问数据库或平台业务 API，
只记录现有默认访问行。拒绝查询参数、额外路径、路径穿越和符号链接。
`GET /zhidie/client/ZhidieDesk-*.exe` 已移除，即使旧 exe 仍在平台磁盘上也返回 404。
安装包由独立下载站提供，发布平台上无需保存任何私钥。

### 客户端与 FFI

公钥只固定在 `src/zhidie_update.rs` 的 `CLIENT_PUBKEY`，不再使用 `ZHIDIE_CLIENT_PUBKEY`。
非 Windows 或 incoming-only 构建返回 `disabled`；缺失、无效或为 0 的 `ZHIDIE_BUILD` 绝不提供更新。
首次状态查询懒启动一个后台线程。自动检查默认开启，启动检查一次，随后每 24 小时检查。
`zhidie-update-auto-check=N` 关闭自动检查后，状态查询、跳过版本、开目录、设置开关均不请求清单；
只有显式 `main_zhidie_update_check()` 请求清单。用户显式安装时仅下载此前已验签清单中的安装包，
不额外检查清单。跳过的构建存入 `zhidie-update-skip`，稍后仅为 UI 操作。

`main_zhidie_update_status()` 返回 JSON 字符串，字段为
`state,current_build,build,version,notes,size_bytes,received,total,error,skipped,auto_check,portable,path`。
大小、received、total 均为字节整数。state 为
`disabled|idle|checking|available|downloading|verifying|ready|installing|failed`。
下载结束后进入 `verifying`，重新从临时文件读取并校验大小与 SHA256；失败删除临时文件并限频记日志。
安装版在调用现有 exe updater 前进入 `installing`，后续退出由原安装流程处理。
现有 updater 不返回最终成败；启动失败仍以原日志为准，不在本通道推断安装成功。
便携版保存为 Downloads 下 `ZhidieDesk-<version>.exe`（不可用时回退临时目录），进入 `ready`，
返回 path 并打开 Explorer 选中文件；同名文件已存在时报错，不覆盖。`skipped=true` 时状态为 idle，
保留被跳过版本的元数据，并拒绝安装该版本。

`main_zhidie_update_check/install/skip/set_auto(on)` 沿用 SyncReturn 字符串接口。
新增 `main_zhidie_update_open_folder()`，返回空串，仅便携版有下载路径时打开 Explorer 选中文件；
无路径、安装版或不支持的平台不操作。下载阶段的进度由 received/total 表示。
不生成桥接文件或修改 Flutter。

匿名 HTTP 工厂位于 `src/hbbs_http.rs`，采用 hbb_common 的代理配置，验证 HTTPS 证书；
单次 GET、不做 HEAD/TLS 探测、不跟随重定向、不发 Referer，使用通用 User-Agent。
不配置 Cookie jar，不附加源站 Authorization 或自定义头，不上传用户/设备标识；
代理凭据仅用于代理认证。原有 HTTP 工厂及其它运行路径不变，上游更新保持禁用。

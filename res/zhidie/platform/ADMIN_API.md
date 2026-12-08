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

- 默认仅监听 WireGuard `10.66.0.1:21120` 与本机 `127.0.0.1:21120`，不监听通配地址。
  常量 `LISTEN`、`LISTEN_LOCAL` 的地址分别可用 `ZHIDIE_LISTEN_WG`、`ZHIDIE_LISTEN_LOCAL` 覆盖，
  共用端口可用 `ZHIDIE_LISTEN_PORT` 覆盖；WireGuard 绑定失败记录错误，继续仅服务本机地址。
- `/zhidie/support`、`/zhidie/lan/join` 在全局写锁外完成 currentUser 鉴权，成功后才进入写锁。
  鉴权失败按来源 IP 滚动 60 秒最多 20 次，其后返回 429，且不再查询 currentUser。
  `self.ip()` 原来只读 socket IP，现与兑换接口一致：仅 socket 来源为 r1 `10.66.0.2` 时信任
  X-Forwarded-For 最后一跳有效 IP，缺失或无效则回退 socket IP；其他来源的转发头不采信。
  此来源规则也用于 enroll 和心跳记录的 `last_ip`，管理权限仍只看 socket 地址。
- 接入 socket 的请求头/body 读取超时 `HTTP_READ_TIMEOUT=15` 秒，回退安装包下载的 socket 写入超时
  `HOST_DOWNLOAD_TIMEOUT=30` 秒，超时或断连会释放唯一下载槽位。该接口读取本地文件，无上游 HTTP 连接。
- 宿主/客户端清单的文件锁统一先于 `STATE_LOCK` 获取；心跳等待 CLI promote-host 的 host.lock 时不会占住本进程状态锁。
- 已知限制（审计 9）：本次未调整同步队列跨进程互斥及重新入队的退避。仍由 SQLite 事务保护持久化读写，
  执行互斥仅限单进程；完整文件锁方案需同时调整执行、入队及状态读取的锁顺序，留待独立修改。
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
    "lease_until": 1798732800, "lease_started_at": 1796100000,
    "rotate_pending": false, "kick_pending": false,
    "support": {"allow": true, "has_debug": false},
    "sync": {"pending": false, "attempts": 0, "error": "", "since": 0},
    "metrics": {"active_sessions": 1},
    "metrics_at": 1764899800, "build": 42, "update_build": 43,
    "os": "windows", "channel": "stable", "hostmon_state": "", "hostmon_set": false,
    "lan": {"online": true, "ip": "100.88.0.5"}          // 没进局域网时为 null
}]}
```
在线 = 15 分钟内有心跳（与 CLI `devices` 一致）。
不返回设备 token、连接 hash、salt 或调试 h1。`lan` 读取进程内 Headscale 节点缓存，后台约每 30 秒刷新；
刷新失败保留最近一次成功结果，冷启动尚无缓存时为 null，`GET /zhidie/admin/lan` 返回空节点列表并记录缓存未就绪。
这些读取以及 `device/state` 回显不等待 Headscale。
`lease_started_at` 记录平台开始当前租约的时间，使用 Unix 秒。普通续期和到期保留此值，重新分配或到期后恢复使用会记录新的开始时间。未分配设备和升级前已经存在且无开始记录的租约返回 `null`。
`sync` 按设备汇总全部后台任务：`pending` 表示有任务（含退避中），`attempts` 为当前任务的最大失败次数，
`error` 为最近更新的非空错误（无错误为 `""`），`since` 为最早任务的创建时间（epoch 秒，无任务为 0）。
错误文本最多 200 字，不含外部异常正文、token、密码或 URL 查询串；设备列表一次查询汇总全部任务。
`metrics_at` 是平台收到最近有效指标的 epoch 秒，未上报时为 0，`metrics` 为 `{}`；
离线设备保留最近数据，客服台应结合时间显示是否过时。`build` 是最近有效上报的构建号，缺省 0。
`update_build` 是该设备生效清单中较新的目标构建号（用于显示「待升级」，通道规则见 §9），无待升级、设备已解绑或 `os == "macos"` 时为 0。

设备列表与设备状态另返回 `arch`（运行构建架构）和 `machine`（原生 CPU 架构）；CLI `devices` 也显示这两列。
`update_build` 按设备目标架构选清单，x64 → arm64 同构建号跨架构升级时也返回该构建号。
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
分配后通讯录/虚拟局域网由后台同步。返回 200 表示本地状态已保存并已入队，外部同步进度看 `device.sync`；
外部服务失败不会使到期、收回、解绑、改名、enroll、rotated 或调试设置失败。
正式客户的分配及试用交接仍同步登录 rustdesk-api 并校验新客户 `user_id`，以便账号不存在时返回 400；
试用占位客户跳过这项校验。账号查询、创建及重置密码仍同步执行，因为响应需反映实际账号结果。

处理历史撤权队列时，客服台用租约开始时间和队列创建时间判定是否仍为原租约。若缺少任一时间，由管理员根据订单和平台设备状态核对。确认仍为应撤销租约后，提交 `state: "free"` 时带上刚核对的 `id`、`ref` 和 `lease_generation`。平台在状态变更前复核机位和代次，客服台收到被控端撤权回执后解除交付限制。

任务持久化在 `sync_jobs`，按 `(device, kind, arg)` 合并，每次入队递增 `seq`，不重置已存在任务的退避或最早创建时间；
进程重启后继续处理。`ab` 按执行时设备状态同步通讯录；`ab_drop` 的 arg 为旧客户用户名，删除旧客户行，
若该客户已恢复为当前客户则跳过；`lan` 按执行时有效租期的当前客户保留节点，否则清理该设备节点，避免迟到任务误删新客户节点。
设备已不存在（404）的任务直接删除；其它失败后 `attempts` 加 1，依次在 10 秒、30 秒、2 分钟、5 分钟后重试，之后每 15 分钟持续重试；
成功仅删除所执行 `seq` 的任务，执行中再次入队的版本保留待下一轮处理。CLI `assign/expire/release/channel` 写入后同步执行一次该设备的到期任务，失败仍保留重试。
心跳仅在可用缓存中发现需要清理的本设备节点时入队：租期无效，或节点不属于当前客户/已过期。
缓存未就绪、刷新失败或超过 30 秒时不据此入队。有效租期在缓存中未命中当前客户的有效节点时，实时查询一次并刷新缓存，
确认仍未加入才签发 authkey；实时查询失败则心跳仍返回 200、省略 `lan`，被控端维持现状。
客户调用 `/zhidie/lan/join` 时仍同步签发 authkey。T3 的「已加入虚拟局域网」检查先查缓存，未命中再实时查询一次。

语义（平台按当前状态做最少的动作）：
- `assigned`：等同 CLI `assign <id> <customer> --expire <expire> --until <until>`。换了客户时旧客户地址簿移除、
  退出局域网、设置 rotate+kick；从 `expired` 恢复时地址簿标签改回 `到期:<expire>` 并写回当前密码 hash
  （置灰期间已换过密码，客户保存的旧密码不需要，地址簿里的 hash 就是新的）。
- `expired`：等同 CLI `expire`（客户行置灰 `已到期`、清 hash、退出局域网、设置 rotate+kick）。已是 expired 则不重复换密码。
- `free`：等同 CLI `release`（客户行移除、退出局域网、设置 rotate+kick）。已是 free 则不重复换密码。
- `expire` 是最后可用日（客户端按此日之后置灰）。客服台传订单的 `end_date`。
- 设备不存在 → 404；客户账号不存在 → 400。
- `until` 为必填的非负有限 epoch 秒数，0 表示无截止。`expire` 可为空，否则须为 YYYY-MM-DD。
  分钟精度的试用直接传对应 unix 秒；同客户延长只更新租期，不新增 rotate/kick、不退出局域网，已有待处理标志保留。
  CLI 不传 `--until` 时，默认 `--expire` 次日 00:00（UTC+8）；两个参数都不传则无截止。
  客服台的宽限小时由客服台计算到 `until`。平台每 30 秒检查已过期租约。
- 更换客户、到期和收回重置为允许调试并清除调试 h1。待轮换时暂不发布旧 hash，收到 rotated 后再写新 hash。
- `expired` 可带 customer 校验当前归属，不一致返回 409；已解绑设备不能再设置状态（409），须重新绑定。
- 无正式账号的试用可使用 `customer:"trial-<试用ID>"` 占位；平台跳过占位客户的 rustdesk-api 账号校验和客户地址簿同步，
  不创建账号或该客户的地址簿行；客服账号原有地址簿逻辑继续保留。
- 试用转正可传 `{"id":"49124750","state":"assigned","customer":"kh1023","until":1798732800,"handover_from":"trial-42"}`。
  仅当当前客户恰为 handover_from 且来源以 `trial-` 开头时才交接；不匹配、来源非试用或状态不是 assigned 返回 409，不作修改。
  成功只更新 customer/expire/until 并入队同步地址簿，保留现有 rotate/kick、调试偏好及票据，不退出局域网。
  不传 handover_from 时仍走原分配路径，普通换客户照常 rotate+kick 并作废旧票据。

### 4.4 改设备显示名
`POST /zhidie/admin/device/rename` `{"id": "...", "name": "..."}` → `{"ok": true}`
地址簿里的 alias 由后台 `ab` 任务更新。

### 4.5 解除绑定
`POST /zhidie/admin/device/revoke` `{"id": "..."}` → `{"ok": true}`
设备置 `revoked`（心跳时客户端收到 revoked 后停用托管），并按 `free` 处理地址簿和局域网。
员工地址簿行也删除；被控端先换密码、断开会话并确认，再清理托管配置。
平台同时清空 `hostmon`、`hostmon_sha` 和 `hostmon_state`。
虚拟机报废、换系统重装前用。

### 4.5.1 被控端发布通道

`POST /zhidie/admin/device/channel`，沿用 §3 的本机 socket 地址和 Bearer 鉴权。

```json
{"id":"49124750","channel":"test"}
→ {"ok":true}
```

`channel` 必须严格为 `test` 或 `stable`，缺失、类型错误或其它值返回 400；设备不存在返回 404。
CLI 等价命令为 `zhidie channel 49124750 test`（切回用 `stable`）。操作幂等，只修改发布通道。
数据库按现有迁移增加 `devices.channel TEXT NOT NULL DEFAULT 'stable'`；设备列表返回此字段。
员工解绑及重新绑定保留原通道，新设备默认 stable。普通客户端通道为本地选项，见 §10。

### 4.6 客户账号
- `POST /zhidie/admin/users` `{"username": "kh1023", "note": "客服台客户#1023"}`
  → `{"username": "kh1023", "password": "随机 10 位", "created": true}`；已存在 → `409`。
- `POST /zhidie/admin/users/reset` `{"username": "kh1023"}` → `{"password": "..."}`
- `GET /zhidie/admin/users?username=kh1023` → `{"exists": true, "devices": ["49124750"]}`
  可附带 URL 编码的 `note` 核对开户备注，返回 `owned` 和 `password_set`。首次设密响应丢失时，客服台须同时核对归属和平台记录的设密成功回执。备注匹配但缺少回执时，平台管理员核对账号后可显式重置密码，客服台再重试。查询只返回布尔值和设备列表。

初始/重置密码只在响应里出现一次，平台和客服台都不保存明文。
平台通过 rustdesk-api v2.7 管理接口（`zhidie-ops` 账号）：先
`POST /admin/user/create {username,nickname,group_id,status:1,remark}`（无 password 字段），再
`POST /admin/user/changePwd {id,password}`。`RDAPI_CUSTOMER_GROUP_ID` 取 ops env，默认 1。
随机密码固定 10 个字符，排除易混淆字符；不存在的账号重置返回 400。
平台逐页查询 rustdesk-api 返回的账号，并按完整用户名匹配。

重置先设置须改密标记并撤销客户连接授权和该客户设备的一次性链接授权，再调用上游设密。
确认上游在写入前拒绝时返回 `502`，恢复之前的须改密状态和仍在有效期内的授权。
超时或上游结果不确定时返回 `502`，保留须改密标记和撤销结果。平台在确认重置成功后写入新的交付代次。

### 4.6.1 员工账号

三个接口沿用 §3 的本机来源和管理 Bearer 令牌，对应客服台的 `PlatformClient.request`。
`owner` 为客服台用户名。客服台按当前员工身份和角色调用，角色只接受 `support` 和 `admin`。

- `POST /zhidie/admin/staff/account` 接收 `{owner, username, password, role}`，返回
  `{username, role, created}`。`created` 表示此次请求新建了 rustdesk-api 账号。账号名须匹配
  `^[A-Za-z][A-Za-z0-9_-]{2,31}$`，按 rustdesk-api 的规则转为小写。
  保留名称包括 `kh`、`trial-`、`zhidie-` 前缀以及 `admin`、`RDAPI_OPS_USER`、
  `RDAPI_STAFF_USER`（均不区分大小写）。一个员工只能绑定一个账号。更换已绑定的账号名返回
  409「你已有知迭账号 X」，重名占用返回 409「账号名已被占用」。
  开户时，平台已有的客户账号名也视为占用，包括到期租约、已撤销设备和客户历史记录中的账号名。
  新建账号使用 `RDAPI_STAFF_GROUP_ID`（默认 1）、`remark=staff:<owner>` 和 `status=1`。
  上游明确拒绝创建且平台确认上游没有该账号时，员工可以换名重试。
  首次设密失败时，平台保留账号名供原员工用同名重试。停用后重新设置密码和角色会重新启用账号。
  新建或绑定变化会立即作废该账号已有的员工会话和连接授权。改密会断开该员工正在进行的远控，
  已签发的连接授权也会在改密成功后立即失效。
- `POST /zhidie/admin/staff/sync` 接收 `{owner, role, disabled}`，返回
  `{ok: true, account: {username, role, disabled}}`。无绑定时返回 `{ok: true, account: null}`。
  `role: null` 或 `disabled: true` 会撤掉角色、立即作废平台上的连接授权和员工会话，并通过
  `POST /admin/user/update` 停用 rustdesk-api 账号。优先使用 `status=0`，兼容需要 `status=2`
  的版本。对已完成开户的账号，上游停用出错时返回 502，平台撤权仍然生效，可重试同一个同步请求。
  停用开户中的账号时，平台按绑定中的用户名查询上游。找到归属匹配的账号时，停用上游账号并作废该用户名的
  员工会话和连接授权，返回 `disabled: true` 的账号。确认上游无此账号时，删除开户记录并返回
  `{ok: true, account: null}`。上游查询或停用失败时保留开户记录，可重试停用。
  `disabled: false` 且带有效的角色时更新已启用账号的角色。停用的账号通过 `staff/account` 重新启用。
- `GET /zhidie/admin/staff/account?owner=<URL 编码的客服台用户名>` 返回
  `{username, role, disabled}`，停用时 `role` 为 `null`，无绑定时返回 `{account: null}`。
  开户中返回 `{username, role: null, disabled: false, pending: true}`，客服台可按同一 `owner` 发起停用。

设密要求 8–32 个字符，至少含一个字母和一个数字。平台通过 `POST /admin/user/changePwd`
传递原始密码，响应、数据库和平台日志均无密码。上游拒绝设密时返回不含上游原文的 502。

平台将绑定和角色保存在 `staff_accounts` 表中。表中的员工角色优先于 `RDAPI_STAFF_ROLES`，
停用后同名环境变量条目也失效。平台签发员工连接授权及复核会话时，会核对绑定的 rustdesk-api 用户 ID。
已有绑定缺少用户 ID 时，需由原员工重新成功设密才能启用平台连接。存量停用记录保留原状态。
新增角色、角色变化、停用和重新启用都会为未撤销的托管设备排队同步地址簿。
员工账号变更的地址簿同步可与机位交付并行，客户撤权和换密仍需等待同步回执。
停用后同步按已记录的行 ID 清理平台创建的默认地址簿卡片。个人卡片、客户卡片及来源未知的历史卡片均保留。

### 4.6.2 客户自助修改密码

`POST /zhidie/account/password` 使用客户端的 `Authorization: Bearer <rustdesk-api 登录令牌>`，
提交 `{"old_password":"…","new_password":"…"}`。平台从令牌取得账号名，通过 rustdesk-api
的 `/api/login` 验证原密码，再经 `/api/admin/user/changePwd` 设置新密码。

- 新密码为 8–32 个字符，至少包含一个字母和一个十进制数字，且须与原密码不同。规则不符或原密码错误返回 `400`，令牌无效返回 `401`。
- 员工账号和管理账号返回 `403`「员工请在客服台「我的知迭」里修改密码」。限制包括已停用的员工绑定、配置的员工角色、`admin`、`RDAPI_OPS_USER` 和 `RDAPI_STAFF_USER`（默认 `zhidie-staff`）。
- 每个账号在滚动 10 分钟内最多有 5 次原密码验证失败。达到上限后返回 `429`，失败记录保存在当前平台进程内。验密从 `127.0.0.2` 连往本机 rustdesk-api，与平台管理登录的 IP 限流分开。
- 成功返回 `{"ok":true}`。平台撤销该账号已签发的客户连接授权，拒绝仍在处理的旧令牌授权请求，并写入新代次。`GET /zhidie/admin/users?username=…&password_generation=1` 返回该代次。密码不进入平台的日志、错误或响应。
- 上游设密报错或超时时，平台核验一次新密码。新密码可用时按成功处理。新密码无法确认时返回 `502` 并保留交付代次和须改密状态。如果同时确认原密码失效，平台撤销客户已有的连接授权并更新 `changed_at`。
- 客户端的改密和随后使用新密码重新登录均要求 HTTPS 证书校验通过，并禁用重定向。

开户成功后或客服开始重置密码时，`GET /zhidie/account/state` 使用同一 Bearer 鉴权，返回 `{"password_change_required":true}`。
标记期间，客户申请云电脑授权、兑换该客户云电脑的一次性连接链接或申请加入虚拟局域网时，平台返回
`403` 和 `{"error":"请先修改初始密码","code":"password_change_required"}`。员工角色的连接授权照常签发。
客户自助改密成功后清除标记，查询返回 `{"password_change_required":false}`。
设置和清除标记时，平台重算 Headscale ACL。标记期间排除该客户和名下云电脑之间的访问规则。
同一变更会给该客户名下的旧版被控端（`managed_auth=0`）排入 `ab` 同步，清空客户地址簿中的 `hash`，并在改密完成后按租约和设备状态恢复。

### 4.7 虚拟局域网（只读）
`GET /zhidie/admin/lan` → `{"nodes": [{"user": "kh1023", "name": "zd-49124750", "ip": "100.88.0.5", "online": true}]}`

客户调用 `POST /zhidie/lan/join` 时，名下须有至少一台租约有效且未撤销的云电脑。有效期包含客服台计入 `until` 的 48 小时宽限期。
员工 `support`、`admin` 可直接加入。其余已登录账号返回 403「云电脑到期后不能再使用虚拟局域网；续费后可以重新加入」。

到期、收回、解绑或换客户导致最后一份有效租约结束时，旧客户即失去虚拟局域网访问资格。平台立即将撤权任务写入 `sync_jobs`，后台删除其在 Headscale 的个人电脑和手机节点，并作废未使用的个人预授权密钥。
后台约每 3 分钟对账补漏。Headscale 出错时，任务保留并按 §4.3 的退避规则重试。清理时复核当前租约和员工角色，客户续费后可以重新加入。
独立 derper 仅在建立 DERP 连接时向 Headscale 校验节点。个人节点删除后无法新建 DERP 连接，已建立的连接仍可能继续转发。
运维须每天定时重启 derper，断开存量连接。客户端重连时重新校验节点，已删除的节点会被拒绝。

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
保留其它操作已设置的 kick。入队同步员工地址簿并保留原有到期、收回、换客户及盐变化的重置规则。
数据库状态修改在锁内，地址簿网络同步由后台任务在状态锁外执行。心跳继续返回 `support:{allow,debug_h1}`；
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

### 7.1 Windows 设备密钥绑定

Windows 被控端的设备请求保留原有 JSON body 和 token，并增加 Ed25519 设备签名。
所有 `self.device(b)` 入口均执行同一验证：`/zhidie/heartbeat`、`/zhidie/rotated`、
`/zhidie/kicked`、`/zhidie/support/host`、`/zhidie/t3/result`、`/zhidie/update/check`、`/zhidie/update/download`。
静态安装包下载不带设备 token，不属于此协议；客户端仍校验发行签名、大小及 SHA256。
`/zhidie/enroll` 支持相同设备签名，签名 path 为 `/zhidie/enroll`，必须携带 `X-Zhidie-Pub`。
只要出现任一签名头就必须验过；成功后在绑定事务内登记公钥，响应 `device_key_reset:false`。
未登记密钥或已撤销的设备仍可无签名 enroll（兼容 Mac、旧客户端），公钥为空，响应 `device_key_reset:true`。
平台依据已登记公钥强制签名，不信任客户端自报的 OS 来免验。

请求头：`X-Zhidie-Ts` 为 Unix 整数秒，`X-Zhidie-Nonce` 为 16 个随机字节的
base64url（无 padding，22 字符），`X-Zhidie-Sig` 为 64 字节 Ed25519 签名的标准 base64。
首次登记必须携带 `X-Zhidie-Pub`（32 字节公钥的标准 base64）；Windows 客户端每次均携带，
已绑定时平台只接受相同公钥。签名对象是以下 UTF-8 字节，末尾无换行：

```text
zhidie-dev-v1\n{path}\n{ts}\n{nonce}\n{sha256hex(raw_body)}
```

`path` 包含 `/zhidie/` 前缀，不含 query；摘要为原始 HTTP body 字节的 SHA256 小写十六进制，
不能解析 JSON 后再序列化。客户端只序列化一次，发送与摘要计算使用完全相同的字节。
时间差绝对值大于 300 秒时返回 `401 {"error":"clock","now":<平台 Unix 秒>}`；
客户端以平台时间减本地时间记住进程内偏移，仅重试一次，并生成新的 nonce 和签名。
该偏移只用于签名时间，不修改租期截止或系统时间。

平台按既有迁移方式新增 `devices.key_pub`、`devices.enroll_code_hash`（均默认空）及 `devices.enroll_at`（默认 0），以及
`nonces(device, nonce, ts)`（`device,nonce` 联合唯一，ts 存接收时间）；
成功验签后在同一事务内去重并登记公钥，清理接收时间超过 600 秒的 nonce。
服务器需要 Python 3.11 和 `python3-cryptography`（Debian 38 的 Ed25519 API 即可，无需 PyNaCl）；
密码库延迟导入，但 `serve` 在监听前检查，缺库立即启动失败。

兼容未签名 enroll 的过渡路径仍采用 TOFU：公钥为空时接受无签名的 token-only 请求；只有公钥与签名均有效才登记。
一旦登记，即使 token 正确，缺签、错签、重放、超时、错路径或 body 改动也均为 401。
因此 token 单独泄露不能冒充已登记设备；签名 enroll 在响应前登记，关闭这条路径的 TOFU 窗口；
无签名 enroll 首次登记前及员工重置后的 TOFU 窗口仍依赖 token 保密。

现有客户端密钥由 Windows SYSTEM 服务首次需要签名时生成，UI 从不读取或生成私钥。
客户端配合签名 enroll 时，需经 SYSTEM 服务生成或读取密钥并签名，UI 仅转交请求与响应。
Ed25519 seed 经 `CryptProtectData`（`CRYPTPROTECT_LOCAL_MACHINE`）加密，写入服务配置目录下
`zhidie-device-key/ed25519.dpapi`，文件头保存绑定 token 的 SHA256（不含 token 明文）；目录采用
`D:P(A;OICI;FA;;;SY)`，文件继承 SYSTEM 专属 ACL。机器范围 DPAPI 允许同机解密，
所以 ACL 必不可少。旧客户端在密钥文件不存在或绑定摘要与当前 token 不符时生成新钥；
签名 enroll 客户端必须在 `device_key_reset:false` 时保留本次签名的 seed，并将文件头绑定摘要更新为新 token，不能因 token 轮换生成新钥。
其他读取、ACL、解密失败一律保留旧钥（ACL 被改动时日志提示需员工撤销后重新绑定），本次请求退回无签名的
token-only——已登记公钥的设备会被平台以 401 拒绝，不削弱验证；服务进程不是 SYSTEM 时同样只发 token-only。
只有员工撤销（心跳返回 `device_key_reset:true`）会让服务删除旧密钥；平台不会对未登记设备下发重置，
因为迟到的重置可能删掉在途签名请求刚登记的密钥，造成永久 401。已知限制：密钥文件不可读、且撤销后在下次心跳前
就重新绑定的设备，会一直以 token-only 工作（与改动前相同，不会被锁死），需员工再次撤销后恢复签名。私钥及 token 不进日志。
UI 的 `/support/host` 操作通过现有 IPC options 的 request/reply 通道交给服务签名，
等待结果后返回；非 Windows 保持原调用路径。

员工 `device/revoke`（含现有解绑流程）清空公钥；已撤销设备不再 TOFU 登记，心跳返回
`device_key_reset:true`，服务删除旧密钥。未撤销且已登记公钥的设备，无签名或 Pub 不是原密钥的 enroll
均为 403「这台云电脑已登记设备密钥，请联系客服撤销绑定后重试」，即使持有正确 token 也不能绕过；
撤销后允许新密钥或无签名重新绑定。通常重新 enroll 仍需有效且有余次的绑定码，已分配设备还需当前 token。
丢失响应的例外：同设备、由已登记密钥签名、绑定码摘要相同，且距上次实际消耗绑定码的 enroll 不超过 600 秒，
无需旧 token、不再扣次数，即使码已耗尽或刚过期也签发新 token；重试不延长窗口，超时或换码恢复正常扣次规则。
每次重试必须使用新 nonce 和签名，原请求原样重放仍为 401；nonce 与公钥、绑定码扣次在同一事务提交。
签名 enroll 返回 `device_key_reset:false` 表示必须保留签名密钥；无签名 enroll 返回 true 表示平台没有登记密钥，按重置流程处理。
**私钥丢失时由员工撤销后重新绑定**；不能凭 token 绕过已登记公钥，也不自动回退。

- `POST /zhidie/heartbeat {id,token,salt,metrics,build,os?,hostmon?}`，salt 使用登录挑战的有效固定密码 salt。
  响应保留 `rotate,revoked,hosts,lan`，新增 `lease_left,kick,next,support:{allow,debug_h1}`。
  数据库更新和响应状态快照在锁内完成；LAN 清理按缓存判断入队，缓存未命中时的实时节点查询与新 authkey 签发在锁外同步调用 Headscale。
- 心跳可增加 `arch:"x64"|"arm64"` 和 `machine:"x64"|"arm64"|""`。前者是运行构建架构，后者是原生 CPU；
  x64 构建在 ARM 模拟层下运行时上报 `arch:"x64",machine:"arm64"`。省略或无效值分别按 `"x64"`、`""` 保存。
  数据库通过现有自动迁移增加 `devices.arch TEXT DEFAULT 'x64'`、`devices.machine TEXT DEFAULT ''`。
- `lease_left`：未分配/已到期/已解绑为 0；有效租约无截止为 -1；否则为剩余秒数。
  `next` 通常为 60；本次下发尚未送达的一次性票据时为 10，后续无待送达票据恢复 60。
  被控端需要支持 10 秒间隔；旧版本夹紧到 30–600 秒的行为须由被控端会话更新。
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
设备列表及心跳的 LAN 节点优先读取进程内缓存；后台 Headscale 刷新、清理、心跳缓存未命中的实时节点查询、新 authkey 获取和安装包网络传输均在状态锁外执行。

## 9. 被控端发布、定时升级与手动更新

被控端只发布 ARM64 版（云电脑都是 Windows on ARM 虚拟机），签名和平台命令都带 `--arch arm64`。
先在本机离线签名（需安装 `cryptography`），再把安装包和信封 JSON 传到平台服务器：

```powershell
python res/zhidie/platform/sign_host_update.py .\ZhidieHost-1.5.4-arm64-install.exe --arch arm64 --version 1.5.4 --build 43 --out .\host-signed.json
```

签名复用普通客户端的 Ed25519 私钥，默认只读取本机 `E:\claude\知迭密钥\client-sign-private.pem`；
**私钥绝不上服务器**。脚本核对 `src/zhidie_update.rs` 的 `CLIENT_PUBKEY` 后，签署
`{"kind":"host","arch":"arm64","version":"1.5.4","build":43,"url":"...","size":52345678,"sha256":"..."}` 的原始 UTF-8 JSON 字符串，
输出 `{"data":"<JSON 字符串>","sig":"<标准 base64 的 64 字节 Ed25519 签名>"}`。
自定义下载地址时，本机签名和服务器发布必须使用相同的 `--url`；build 必须与安装包的 `ZHIDIE_BUILD` 一致。

服务器 CLI（`zhidie` 为平台脚本的现有入口）：

```sh
zhidie publish-host /path/ZhidieHost-1.5.4-arm64-install.exe --arch arm64 --version 1.5.4 --build 43 --signed /path/host-signed.json --notes '维护修复'
zhidie update-status --arch arm64
zhidie update-resume --arch arm64
```

`publish-host` 接受非空、最大 400 MiB 的 exe 安装包。签名和发布都须提供安装包的 `--version`，发布时与签名清单逐项核对。
`--build` 必须为正整数（最大 2⁶³−1）并与编译时的 `ZHIDIE_BUILD` 一致。`--notes` 可省略（最多 8192 字符）。
第十版默认直接从 sg1 静态站下载，不再让所有主机经过 r1 → WireGuard → Python 传输安装包。
发布参数：

| 参数 | 默认值 / 行为 |
|---|---|
| `--channel test\|stable` | stable；stable 写 `updates/host.json`，test 写同 schema 的 `updates/host-test.json` |
| `--signed FILE` | 本机生成的签名信封；服务器校验结构、签名编码及 kind/build/url/size/sha256 与发布参数和安装包一致，保存为 host.json 的 `signed`，不在服务器验签。默认必须提供 |
| `--unsigned` | 仅 test 通道保留 v10 兼容开关。正式版及从 test 晋级必须提供含版本号的签名清单 |
| `--url URL` | `HOST_DL_TEMPLATE`：`https://relay-sg.fancr.top/zhidie/dl/ZhidieHost-<build>.exe` |
| `--canary ID` | 发布后以本通道清单为生效清单的设备中，按 ID 排序的首台在线、未解绑、构建号低于目标的 Windows 设备；在线指最近 900 秒内出现；无合格设备或指定设备不合格则拒绝发布 |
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
成功后原子替换 `/opt/zhidie-platform/updates/host.json`（stable）或 `host-test.json`（test）；失败保留旧清单。CLI 与服务通过 `host.lock` 协调两通道的状态写入。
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

管理接口 **GET `/zhidie/admin/update`** 保留原 stable 单通道响应；stable 的 arm64 被控端发布后返回 arm64 那份（带 `arch: "arm64"`），之前返回 x64 那份。
单通道状态为上述清单加顶层 `devices` 数组，
每项包含 `id`、`state`（waiting/offered/done/stalled）与 `offered_at`（waiting 或未下发即完成时为 null）。
`rollout` 包含 phase、paused/reason 等状态；管理接口沿用 loopback + Bearer 管理令牌认证。
尚未发布或清单无效时返回 `null`，无效清单记录错误。旧清单缺少 rollout 时仅保留回退下载，不批量下发；需重新发布。
`update-status` 在存在有效 test 清单时同时返回 `{"stable":<状态或null>,"test":<状态>}`；
没有有效 test 清单时保留原 stable 单通道输出，以兼容既有脚本。
`update-resume` 默认只恢复 stable；`update-resume --channel test` 只恢复 test。

### test 发布与晋级

设备 `channel=test` 且存在有效 test 清单，且 test 的 build ≥ stable 的 build（或 stable 不存在）时，
生效清单为 test；其余设备使用 stable。生效清单缺失则不下发更新。
每份清单的金丝雀、批次名额、完成和停滞状态仅统计以它为生效清单的设备；通道切换后移除旧清单中的条目。
金丝雀阶段若原金丝雀已不属于该生效清单，按当前符合条件的设备 ID 顺序重新选择；无候选则等待。
已暂停的金丝雀被移出通道后，重选金丝雀不会清除原 `paused/reason`，新金丝雀仍收不到更新。
此时需执行对应通道的 `update-resume --channel X`（X 为 `test` 或 `stable`）；
`update-status` 的 `rollout.reason` 保留原暂停原因，`resume_hint` 提示该通道的恢复命令。
心跳的 `update` / `update_signed`、管理列表的 `update_build` 和定时升级的回退下载均按此规则选清单。
两通道共用 build 和安装包命名空间，同一个 build 应始终对应同一个安装包。

```sh
zhidie channel 1003 test
zhidie publish-host /path/ZhidieHost-install.exe --version 1.5.4 --build 44 --signed /path/host-signed.json --channel test --canary 1003 --batch 2
zhidie update-status
zhidie promote-host --canary 1001 --batch 5
```

`promote-host` 重新校验 test 清单及本地安装包 SHA256，将其 `build/file/sha256/size/url/notes/signed`
原样写成新的 stable `host.json`，复用同一个安装包文件和签名信封，不上传、不重新签名，test 文件保留。
stable rollout 重新从金丝雀开始；`--canary` 可省略，`--batch` 默认 5，均在晋级后的 stable 生效设备中选择。
没有有效 test 清单、安装包校验失败或没有合格 stable 金丝雀时拒绝晋级，原 stable 清单保留。
签名 `data` 不含 channel，`sign_host_update.py` 与 `sign_client_manifest.py` 均无需通道参数。

### 架构参数

`sign_host_update.py`、`publish-host`、`promote-host`、`update-status`、`update-resume` 均接受
`--arch x64|arm64`，默认 x64，沿用原文件、URL、签名字段和输出格式。
ARM64 使用 `updates/host-arm64.json`（stable）、`updates/host-test-arm64.json`（test），
静态安装包名为 `ZhidieHost-<build>-arm64.exe`，默认 URL 为
`https://relay-sg.fancr.top/zhidie/dl/ZhidieHost-<build>-arm64.exe`；本地回退副本为 `host-<build>-arm64-<sha256>.exe`。
ARM64 的签名 `data` 必须带 `"arch":"arm64"`；x64 的 `data` 必须不含 `arch`，发布、读取和晋级均核对。

Windows 设备运行 ARM64 构建时仍以 ARM64 为目标；其余设备仅在 `machine == "x64"` 时目标为 x64，
`machine == "arm64"` 或未知（`""`，包括旧版本未上报）均以 ARM64 为目标。
云电脑均为 ARM VM，后续仅发布 ARM64 被控端；旧被控端忽略签名中的 `arch` 字段，接受更新构建，因而可升级到原生 ARM64。
ARM64 构建不回退到 x64；ARM 或未知机器上的 x64 构建在其通道没有生效的有效 ARM64 清单时继续使用 x64。
升级条件为目标 build 更高，或 build 相等但运行架构不同；金丝雀和 `done` 同时要求 build 与 arch 匹配。
两种架构分别应用原有通道规则，并独立记录批次、停滞与暂停/恢复状态；
`update-resume --channel test --arch arm64` 只恢复 ARM64 test。
手动检查与回退下载也按设备架构选清单；运行 ARM64 构建且无有效清单时检查返回 `{"status":"latest"}`，下载返回 404。

```sh
zhidie publish-host /path/ZhidieHost-1.5.4-arm64-install.exe --version 1.5.4 --build 44 --signed /path/host-arm64-signed.json --channel test --arch arm64
zhidie update-status --arch arm64
zhidie promote-host --arch arm64
```

### 托管云电脑连接授权

新版客服台依赖下面的设备状态和设密代次接口。平台维持旧客服台的开户冲突和显式重置约定。客户端使用 RustDesk API 登录身份向 `POST /zhidie/connect/grant` 申请设备授权。Windows 被控端用设备凭证向 `POST /zhidie/connect/verify` 校验连接时的挑战响应、角色及当前租约代次。租约客户只能连接自己的设备。新版被控端对通用设备密码、点击放行及旧会话快捷认证拒绝授权。

客服台「连接」链接携带设备 ID 和机位。客户端在授权请求中提交 `ref`（例如 `vm:123` 或 `host:456`）。平台仅在设备归属一致且该机位登记唯一时签发授权，并在响应中返回已核验的 `ref`。机位不符或重复登记时返回 409。

带 `vm:` 机位的托管连接授权会保存机位、设备 ID 和签发时的租约代次。握手验证挑战响应后，平台复核该设备仍是原机位唯一未撤销的登记设备，并核对授权中已有的租约代次。复核通过的授权仅可使用一次。设备解绑、改绑、机位重复登记或代次变化时，平台返回 403「连接未获平台授权」并作废这次授权。未记录机位的授权沿用原有握手规则。

支持重连的 VM 授权返回 `retry_vm_grant: true`。原窗口重连时，同一登录账号可以提交原授权的 `retry_password` 和同一设备 `id`、`ref` 申请新的单次握手授权。原授权的有效期仍为上限，平台重新核对账号角色、机位、租约代次和客户调试设置。到期后须重新打开客服机位链接。VM 机位授权独立存储，回滚到使用七列授权表的旧平台时，普通授权仍可签发，已签发的 VM 机位授权需要重新申请。

客服台通过 §4.6.1 的接口为每位员工绑定独立的 RDAPI 账号，并同步角色和停用状态。`RDAPI_STAFF_ROLES` 仍可为表中未登记的账号提供角色。`support` 和 `admin` 可协助云电脑，`host:` 宿主机仅允许 `admin` 连接。租期内员工须先取得客户同意。客户关闭调试时，还须在客户端输入调试密码。旧共享员工账号的角色默认不启用。

租期结束后，原客户失去连接权限。云电脑即使尚未回收，`support` 和 `admin` 也可直接申请 90 秒连接授权，无需客户同意或调试密码。平台在被控端换密回执待确认时暂停签发及复核。到期后的员工连接复核返回 `until: 0`，表示连接不受原租期截止时间限制，仍检查租约代次、员工账号和设备状态。

客服台通过 `GET /zhidie/admin/capabilities` 和 `GET /zhidie/admin/device/status?id=…&ref=vm:…&require_unique_ref=1` 核对交付条件。新交付需要设备归属正确、登记唯一、被控端在线并具备 `managed_auth`。已有租约的续费和撤权沿用原有对账流程。正式下载按钮统一走平台验签后的 stable 下载入口。

已绑定知迭的云电脑通过 UU 新交付前，客服台调用 `POST /zhidie/admin/device/uu-handover {id,ref}`。平台核验机位归属和旧租约撤权回执，等待已确认的本机删除结束。返回 `{"ok":true}` 时，交接前的本机扫描许可已失效。客服仍在云电脑内进行实际清理。

旧客服台用 `POST /zhidie/admin/users {username,note}` 开户，账号已存在时返回 409，由调用者继续调用 `POST /zhidie/admin/users/reset {username}`。新版客服台首次开户发送 `require_password:true`，只允许继续已核对归属且仍待首次设密的账号。若首次设密完成后响应丢失，`GET /zhidie/admin/users?username=…&note=…` 返回 `owned` 和 `password_set`，供客服台确认开户结果。首设或重置成功时返回一次性显示的 `password` 及 `password_generation`。持有一次性密码的交付弹窗在复制前，通过 `GET /zhidie/admin/users?username=…&password_generation=1` 核对当前代次。两种查询都只返回状态，不返回密码。

仅本次心跳带有效 `build`、`os != "macos"`、设备未解绑、构建号低于目标且灰度允许下发时，响应增加：

```json
{"update":{"build":43,"sha256":"<64位摘要>","size":52345678,"url":"https://relay-sg.fancr.top/zhidie/dl/ZhidieHost-43.exe"},"update_signed":{"data":"<本机签署的原始 JSON 字符串>","sig":"<base64>"}}
```

v10 继续读取 `update`；签名发布同时原样下发 `update_signed`。v11+ 只读取 `update_signed`，
下载前用固定 `CLIENT_PUBKEY` 验签并要求 `kind=="host"`，缺失或无效时拒绝并记录节流的固定日志，
不回退读取 `update`。大小与 SHA256 均取自签名内的数据；静态下载和平台回退下载执行相同校验。
普通客户端的严格字段校验拒绝 host 信封，host 也拒绝没有 `kind:"host"` 的客户端清单。

主机使用不携带 token、请求体或自定义业务请求头的 GET 下载此 URL，不跟随重定向。
静态下载失败（含状态、流读取、大小或摘要失败）才回退调用 `POST /zhidie/update/download {id,token}`。
POST 保留 5f90b607 的严格 TLS 优先、连接失败时复用心跳缓存 TLS 设置的行为，以及原有大小/SHA256 检查。
回退路由使用设备凭证（错误/缺失 token 或已解绑为 403），无有效发布为 404；
同一平台进程最多一个回退流，其余立即返回 503，主机在下一个六小时尝试窗口重试，不排队等待。
成功响应 `application/octet-stream`，带 `Content-Length`，每次最多读取/发送 64 KiB，
发布和下载均不将整包读入内存。

### 定时升级

构建号来自编译时 `option_env!("ZHIDIE_BUILD")`，缺省或无法解析时为 0；
知迭 CI 使用 `github.run_number`。仅 Windows ZhidieHost 已绑定时处理升级：独立线程经 HTTPS
收到 offer 后均匀随机等待 0–600 秒，再下载到独占创建的临时文件，验证大小与 SHA256（主机保留原 2 GiB 上限），等待入站已认证会话归零，
再复用现有 updater 的 Windows exe 安装路径。解绑/重绑后取消等待，临时文件在成功交给安装器或失败后删除。
单个 option `zhidie-update-attempt` 保存 `<build>:<下载截止时间>:<最近尝试时间>`（Unix 秒；未开始尝试为 0），
重启沿用原定时间，不重新随机。兼容 5f90b607 的 `<build>:<尝试时间>`；下载尝试之间至少六小时，
同一时刻仅一项升级任务，失败记录不含凭证和下载地址的日志。
上游 `api.rustdesk.com` 自动升级保持 `allow-auto-update=N`，本通道不启用上游更新检查。

已知限制：发布恰逢心跳与下载之间切换版本时，大小/摘要不符将干净失败，最多 6 小时后重试；
仍有入站会话时持续等待。空闲检测沿用现有安装流程的检查方式，不阻止检查之后的新连接。
安装器沿用原有日志报告结果，客服台以升级后心跳的 `build` 确认完成。

### 手动检查与更新

客服台绑定云电脑时使用固定下载入口 `https://rdapi.fancr.top/zhidie/host/download`。
匿名 `GET /zhidie/host/download` 读取并校验 `updates/host-arm64.json`（stable 的 arm64 被控端还没发布时读 `updates/host.json`），返回 `302` 和 `Cache-Control: no-store`，
跳转目标为 stable 清单中的安装包 URL。stable 清单缺失、为符号链接、校验失败或缺少下载 URL 时返回 `404`。

已安装并绑定的 Windows ZhidieHost 可在「设置 → 常规 → 软件更新」手动检查正式版。
`POST /zhidie/update/check {id,token,build}` 使用设备认证，只查询 stable 清单，不修改心跳、通道、灰度名额或租期状态。
同构建或更旧的正式版返回 `{"status":"latest"}`，较新的正式版返回 `{"status":"available","update_signed":…}`，
正式版暂停时对低版本设备返回 `{"status":"paused"}`。没有有效清单时返回 404。
手动检查独立于定时下发队列，尊重 stable 的暂停状态，即使设备加入 test 通道也查询 stable。

手动更新所用的新清单必须带签名内的 `version`，签名工具以安装包自身版本作为 `--version` 参数。
旧清单仍可用于定时更新，手动检查会提示缺少版本号。手动入口使用同一个固定公钥验签，只有构建号更高才显示安装选项。
用户确认后再次核对 stable 发布，随即复用静态下载、大小/SHA256 校验和 Windows 安装器，并与定时更新互斥。
手动安装不经过定时升级的随机等待、六小时冷却或空闲会话等待，服务重启会短暂中断远程连接。
需要平台回退时同一路由额外传 `channel:"stable"` 和已确认的 `build`，版本变更或暂停时返回 409。

## 10. 普通客户端自选更新

此通道用于 Windows 普通 ZhidieDesk。ZhidieHost 的定时升级和手动更新见 §9。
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

2. 仅将安装包上传到下载服务器 sg1（43.160.221.131，只能经客服服务器跳转），远端文件名必须与清单 URL 对应。不要传私钥。

```powershell
scp -i ~/.ssh/id_ed25519_fancr_sg -o "ProxyCommand=ssh -i ~/.ssh/id_ed25519_fancr_sg -p 5522 -W %h:%p root@47.80.64.97" .\ZhidieDesk.exe root@43.160.221.131:/srv/zhidie-dl/ZhidieDesk-1.4.5.exe
```

这对应 `https://dl.fancr.top/zhidie/ZhidieDesk-1.4.5.exe`（sg1 与 ZhidieHost 安装包共用 `/srv/zhidie-dl/`，
同一文件也可经 `https://relay-sg.fancr.top/zhidie/dl/` 取得；每日清理按产品保留最新 5 个，以及 30 天内的文件）。
hk2 已退役，不要再往 hk2 上传。已发布版本文件不应覆盖，
以免已取得旧清单的客户端下载时摘要不符。`--url` 指定其它受允许地址时，须自行放置同一 exe。

3. 将 `latest.json` 传到平台服务器，然后在平台服务器执行：

```sh
zhidie publish-client /tmp/latest.json
```

`publish-client` 接收一个签名清单文件和可选 `--channel test|stable`（默认 stable），验证结构、字段类型/范围、URL 与签名编码，
stable 原子安装到 `/opt/zhidie-platform/updates/client/latest.json`，test 写 `updates/client/test/latest.json`，失败保留旧清单。
它不签名、不加载任何密钥、不复制/提供 exe，也不在服务器验证签名真伪；签名由客户端验证。
平台脚本只需 Python 标准库，无 cryptography 或 OpenSSL 依赖，已移除 `gen-client-key`。

测试通过后直接晋级，复用已有信封，无需再运行签名脚本：

```sh
zhidie publish-client /tmp/latest.json --channel test
zhidie promote-client
```

`promote-client` 按发布规则重新校验 test 清单后，将完整原始文件字节原子替换到 stable；
`data` 和 `sig` 均不改动，test 清单保留。缺失、符号链接、校验或写入失败时保留原 stable。
`publish-client` 与 `promote-client` 复用 `host.lock`，将版本比较和原子替换放在同一跨进程锁内，
避免较早开始的晋级覆盖并发发布的较高 stable 版本；共用锁可避免引入第二把锁及锁序问题。

`publish-client`、`promote-client` 新增 `--arch x64|arm64`（默认 x64）。ARM64 stable/test 分别写入
`updates/client/arm64/latest.json`、`updates/client/test/arm64/latest.json`，对应匿名路由
`/zhidie/client/arm64/latest.json`、`/zhidie/client/test/arm64/latest.json`。
签名 schema 不变（不增加 arch 字段），URL 应指向 `ZhidieDesk-<ver>-arm64.exe`；晋级只操作所选架构，原路由及文件保留。

### 清单与公开接口

UTF-8 JSON，最大 64 KiB：

```json
{"data":"{\"build\":44,\"version\":\"1.4.5\",\"sha256\":\"<64位十六进制>\",\"size\":123456789,\"url\":\"https://dl.fancr.top/zhidie/ZhidieDesk-1.4.5.exe\",\"notes\":\"更新说明\",\"published\":1796342400}","sig":"<base64 Ed25519 detached signature>"}
```

`data` 是 JSON 文本字符串；`sig` 是其 UTF-8 原始字节的 64 字节 Ed25519 分离签名的标准 base64，
不预先哈希或重新序列化 data，不是 Ed25519ph。`published` 是非负 epoch 秒。
客户端用 sodiumoxide `crypto::sign::verify_detached` 与 Rust 常量公钥验签。
URL 仅允许 HTTPS、`fancr.top` 或其子域，禁止用户信息、显式端口（含 443）、查询串和片段。

平台提供匿名 `GET /zhidie/client/latest.json`（stable，v10 路径保持不变）和 `GET /zhidie/client/test/latest.json`：不鉴权、不访问数据库或平台业务 API，
只记录现有默认访问行。拒绝查询参数、额外路径、路径穿越和符号链接。
`GET /zhidie/client/ZhidieDesk-*.exe` 已移除，即使旧 exe 仍在平台磁盘上也返回 404。
安装包由独立下载站提供，发布平台上无需保存任何私钥。

客服台默认使用固定公网地址 `https://rdapi.fancr.top/zhidie/client/download`。匿名 GET 仅读取并校验
stable 清单，返回 `302`、`Location` 和 `Cache-Control: no-store`。目标 URL 遵守上述下载域与格式限制。
stable 清单缺失、为符号链接或校验失败时返回 `404`。

### 客户端与 FFI

公钥只固定在 `src/zhidie_update.rs` 的 `CLIENT_PUBKEY`，不再使用 `ZHIDIE_CLIENT_PUBKEY`。
隐藏本地选项 `zhidie-update-channel` 仅在值严格为 `test` 时启用 test，无 UI；其它值均使用原 stable 检查路径。
test 检查读取 stable 与 test 两份清单，各自独立验签，选 build 较高者（相同则选 test）；404 视为缺失，
两份都缺失则 idle。其它 HTTP、读取或验签错误按现有检查失败策略处理；跳过版本及已安装 build 规则不变。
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

## 11. 一次性连接链接（第十一版，平台部分）

### 管理接口

以下三条沿用本机 socket 来源（127.0.0.1 / ::1）与管理 Bearer 双重鉴权；转发头不能绕过本机限制。

`POST /zhidie/admin/tickets`

```json
{"id":"49124750","by":"客服甲","minutes":10,"until":1798732800}
→ {"ticket":"<T>","url":"https://rdapi.fancr.top/zhidie/go#t=<T>","expires":1798732800}
```

- `by` 必填，最多 64 字符；`minutes` 为 1–60 的整数，省略为 10；可选 `until` 为非负有限 unix 秒。参数错误 400。
- 截止为 `min(now + minutes*60, until（若提供）, lease_until（非零时）)`，保留传入的秒精度；不会按日取整。
- 未绑定或已解绑 404；未分配、租期已过、上述截止不晚于 now 返回 409 `{"error":"租期已结束，不能生成链接"}`。
- 客户关闭客服调试返回 409 `{"error":"客户已关闭客服调试，无法生成连接链接，请让客户提供调试密码"}`。
- 每设备最多 3 张有效未用票据，超出 409 `{"error":"每台设备最多 3 张未用未过期的票据"}`。
- T 为 32 随机字节的无填充 base64url（43 字符），只在本次响应出现；链接用 `#t=`，不放查询参数。

`POST /zhidie/admin/tickets/revoke {"id":"49124750"}` → `{"revoked":2}`。
删除该设备全部未用票据（含已过期的），保留已用记录；重复返回 0，下次心跳全量列表自动移除对应 h1。

`GET /zhidie/admin/tickets?id=49124750`

```json
[{"created":1798732000,"expires":1798732600,"by":"客服甲","delivered":true,"used":false}]
```

按 created 排序，只返回以上五个字段，不返回 T 或任何哈希。管理签发/列表响应禁止缓存。
客服台可记录操作者、设备与截止时间，不能记录链接、T、P、G。

### 密钥与心跳

- `/etc/zhidie/otp.key` 为原始 32 字节；平台 `serve` 首次启动自动生成，创建权限 0600，读取时保持 0600。
  服务应以 root 运行，使文件归 root；已有文件不会被替换。错误密钥/文件权限错误返回固定 503，不记录文件内容。
- `P = base64url(HMAC-SHA256(K_otp, b"zhidie-otp\0" + T))[:20]`，base64url 不带填充。
  签发时仅计算 `h1 = base64(SHA256((P + salt).encode("utf-8")))`，兑换时从 T 重算 P。
- 数据库存 ticket_hash（sha256(T) hex）、device、by、created、expires、delivered_at、used_at，以及 otp_h1 和签发时的 salt。
  h1 是 120 位随机秘密的加盐 SHA-256，与 devices.hash 属于同类验证哈希；不持久化 T/P/G。
  旧表自动补齐新增列，已有 h1 的有效未用票据在重启/部署后仍可派发和兑换；缺少 h1 的旧记录不可兑换。
- 心跳请求支持 `otp_used:["<h1 前12字符>"]`，只匹配该设备的未用票据；已标记 used_at 的重复确认忽略。
  非列表、非字符串或长度不为 12 的项目忽略。
- 心跳每次全量返回 `otp:[{"h1":"<base64 32字节>","until":1798732600}]`；发送时记录 delivered_at。
  首次送达一批票据的响应 `next=10`，无待送达票据后 `next=60`。无有效票据返回 `otp:[]`。
- 设备解绑、租期到点、调试关闭时不下发，兑换也拒绝。关闭调试、换客户、到期处理或收回时作废未用票据，
  避免重新开启或重新分配后恢复旧链接。缩短租期会收紧心跳 otp.until；同客户延长不延长已有票据。

设备心跳或重新绑定导致 salt 改变时，清空旧 salt 对应未用票据的 otp_h1，排除出心跳并统一兑换 404；
即使随后恢复原 salt，旧票据也不恢复，须重新签发。平台不尝试从哈希重算 P。
限频桶仍在内存，按单个服务进程部署。客户端与被控端的协议接入、真实断线由各自会话实现。

### 匿名落地页与兑换

`GET /zhidie/go` 返回内置中文 HTML，`Cache-Control: no-store`、`Referrer-Policy: no-referrer`；不打开数据库。
下载地址读取本地 `updates/client/latest.json` 的合法 url（沿用普通客户端 HTTPS 下载地址校验），
未发布或无有效 url 时为 `https://dl.fancr.top/zhidie/`。HTML 不含请求中的票据，GET/链接预览永远不兑换或消费。

页面只从 location.hash 取 T，JS 校验 43 字符 base64url；微信/QQ 提示「点右上角，在浏览器中打开」。
其它浏览器尝试 `zhidiedesk://zhidie-go/<T>`，约 2 秒后仍在前台显示「打开知迭客户端」重试及「下载安装知迭客户端」。
页面不会通过 HTTP 请求传送票据；客户端自行向固定 API 地址兑换，不能使用链接指定的服务器。

`POST /zhidie/go/redeem {"t":"<T>"}`，匿名，响应均禁止缓存：

- 200 `{"id":"49124750","password":"<P>","grant":"<G>","grant_expires":1798732300,"name":"云电脑"}`。
  事务中原子设置 used_at，提交后才响应；并发只能成功一次，之后统一 404。
- 202 `{"wait":5}`：票据有效但尚未 delivered，不消费；客户端每 5 秒重试，最多 90 秒。
- 无效输入、不存在、已用、过期、作废、设备无有效租期/已解绑/关闭调试统一 404 `{"error":"链接无效或已过期"}`。
- 令牌桶：每来源 IP 容量 10、每秒补 10/60；全局容量 300、每秒补 300/60；超出返回 429
  `{"error":"请求过于频繁，请稍后再试"}`。包含格式错误和等待请求；GET 不计入兑换限频。
  直连取 socket IP；仅 socket IP 为 `10.66.0.2` 时信任 X-Forwarded-For 最后一跳有效 IP，缺失/无效则回退 socket IP。
  其它来源的 XFF 与 CF-Connecting-IP 一概不参与兑换限频。

`/etc/zhidie/relay-grant.key` 由网络会话配置，32 字节密钥的单行标准 base64（44 字符，带填充，可有行末换行），root 0600；
HMAC 使用解码后的原始 32 字节，不使用 base64 文本。平台不会生成或替换该文件。
存在时 G 为 `zg1.<payload>.<sig>`，payload 是无填充 base64url 的 JSON
`{"p":"<目标ID>","e":<now+300的unix整数秒>,"j":"<16随机字节hex>"}`；
sig 为 `base64url(HMAC-SHA256(K_grant, ("zg1."+payload).encode("ascii")))`。
payload、sig 均为 base64url 无填充；紧凑 JSON 字段顺序为 p/e/j，p 为字符串，e 为整数，j 为 32 位小写 hex。
密钥缺失、非法 base64、长度不为 32 字节或不可读时，兑换仍成功返回 id/password，`grant=""`、`grant_expires=0`，
正常消费票据，不返回 503。stderr 至多每 60 秒输出一条固定提示，不包含密钥材料、文件路径或异常文本。

固定测试向量：key 行 `AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=`（解码为 0x00..0x1f），
payload JSON `{"p":"123456789","e":1796400000,"j":"00112233445566778899aabbccddeeff"}`；G 为
`zg1.eyJwIjoiMTIzNDU2Nzg5IiwiZSI6MTc5NjQwMDAwMCwiaiI6IjAwMTEyMjMzNDQ1NTY2Nzc4ODk5YWFiYmNjZGRlZWZmIn0.lw5KHEsFQatCQKSCyf5YS4uKsIisnVu8j48pc4dABJU`。

### 日志、验证与回归面

`/zhidie/go*` 的默认访问/错误日志仅输出固定路径前缀与状态码，丢弃查询、路径后缀、转发头与错误消息。
新链接路由的内部异常只记录固定错误文本；不输出 T、P、G、请求/响应体。Caddy 配置本次未改，部署时由网络会话核实日志。

回归面仅在 `zhidie_platform.py`：数据库新增 tickets 表及 h1/salt 持久化列；HTTP 分发新增三条管理接口及两条匿名接口，
链接响应禁缓存和日志脱敏必需；心跳新增 otp 与短轮询；分配客户切换、租期结束及两条调试开关路径只增加未用票据作废钩子，
防止旧授权恢复；心跳与重新绑定在 salt 改变时使旧 h1 失效；试用占位客户的分配/收回/地址簿跳过账号查询，
device/state 显式交接走不换密码、不踢线的独立函数；serve 增加密钥初始化。
这些是票据跨部署存活及试用转正所必需；无 handover_from 的正式客户路径、同客户续租、缩短和已有到期 rotate/kick 保持原逻辑。
`test_zhidie_platform.py` 增加契约回归覆盖，`ADMIN_API.md` 为本文说明；未修改 Rust、Flutter、工作流或代理配置。

本地验证：`python -m unittest res/zhidie/platform/test_zhidie_platform.py -v`；
`python -m py_compile res/zhidie/platform/zhidie_platform.py res/zhidie/platform/test_zhidie_platform.py`。
测试覆盖预览不消费、202 不消费、单次/并发兑换、过期/撤销、心跳派发及使用确认、限流与 XFF、HMAC、日志脱敏、
固定签名向量、密钥降级与日志节流、模块重载后票据存活、salt 永久失效、试用占位与交接不 rotate/kick、
交接不匹配无副作用和分钟截止。真实协议拉起、未登录中继及会话到点断开仍需跨组件联调。

## v11：云电脑 T3 Code

`POST /zhidie/t3`，Bearer 为 rustdesk-api access token，请求 `{id, action, pk}`。
`action` 仅支持 `install|uninstall|pair|status|bridge-on|bridge-off|ssh-add-target|ssh-test|ssh-remove|connect-on|connect-off|connect-status`，`pk` 为临时 X25519 公钥的标准 base64（32 字节）。
`bridge-on`（知迭本机桥）另需 `bridge_ip`（100.88 地址）和整数 `bridge_port`（1024–65535），格式不对 400；
该地址必须属于同一客户在 Headscale 中的其他节点（不能是这台云电脑），否则 409「本机不在当前账号的虚拟局域网中」。
这两个字段原样随心跳派发给宿主；`bridge-off` 不带。
`ssh-*`（其他服务器，仅密钥登录）都要 `ssh_alias`（`[a-z0-9-]`，1–32，不以 - 开头）；`ssh-add-target` 另需
`ssh_name`（≤40 字，无空白、控制字符和 shell 符号）、`ssh_host`（域名或 IP）、整数 `ssh_port`（1–65535）、
`ssh_user`（`[A-Za-z0-9._-]`，不以 - 开头），不合格 400。这些字段随心跳派发；其余动作只带 `ssh_alias`。
宿主结果的 sealed 为 `{alias,status,message?,pubkey?,fingerprint?}`。
鉴权沿用 support：currentUser 必须是当前有效租期的设备客户；trial- 占位客户拒绝操作。
Headscale 中该客户的 `zd-<id>` 节点必须有 100.88 地址，否则 409「云电脑尚未加入虚拟局域网」。
清单未发布时 409「T3 Code 尚未发布」。控制端提交的 url、sha256、size、version 均不采用。
成功返回 `{job}`（16 随机字节的小写 hex）；同设备已有待办任务时 409。
每设备每分钟最多 6 次合法动作请求（含后续前置条件失败与任务冲突），超限 429；poll 和宿主结果不计入。

任务和密文只在单个平台进程内存中保存，重启后不恢复。全平台同时最多派发 2 个 install，
其余等待槽位，空位由下一次心跳领取；心跳重复派发同一任务供宿主确认/重传结果，宿主只执行一次。
有排队或运行任务时 `next=10`；获准执行的心跳增加 `t3:{job,action,pk,version,url,sha256,size,expires_in,bridge_ip?,bridge_port?,ssh_*?}`。
`expires_in` 是距提交后 900 秒过期的剩余秒数（向下取整，包含排队耗时）；被控端执行预算为
`min(840, max(0, expires_in - 60))` 秒，预留回报和安全余量；字段缺失时仍使用原有 840 秒。
任务从提交起 15 分钟超时，下一次心跳/任务请求/轮询标为 failed 并释放槽位。
客户、设备 token 或租期失效后拒绝交付并清除密文；外部鉴权和 Headscale 查询不占 STATE_LOCK。

`POST /zhidie/t3/result` 使用设备 `{id,token,job,state,step,version,ip,port,healthy,msg,sealed}`，
state 仅 `running|done|failed`。终态报告幂等，重复报告不能恢复已消费的 sealed。
`POST /zhidie/t3/poll` 使用客户 Bearer 和 `{id,job}`，返回
`{state,step,version,ip,port,healthy,msg,sealed?}`；sealed 仅返回一次，立即从内存删除。
sealed 是 libsodium sealed box 加密的 `{url,app,expires}`（`bridge-on` 为宿主生成的 `{token}`），平台无法解密。
所有 T3 响应禁止缓存；T3 访问和异常日志不包含请求内容、查询参数、公钥或密文。

数据库迁移新增 `t3_version/t3_ip/t3_port/t3_state/t3_at` 摘要列，以及 `t3_owner` 租约归属字段。
`GET /zhidie/admin/devices` 的每台设备增加 `t3:{version,ip,port,state,at}`，无摘要时为 null。
链接和令牌不写入数据库。宿主的临时任务文件无秘密，结果文件仅含摘要和配对密文，读取后删除。

发布命令：`zhidie_platform.py publish-t3 --version 0.1.13 --sha256 691457b9fb0fec2de132a0da1e801997a79e9be9c148981d291c37bf6d312a3e --size 170018815 --url https://dl.fancr.top/zhidie/t3-0.1.13-win32-x64.zip`。
version 必须为三段数字，sha256 为 64 hex，size 为正整数字节数（最多 2 GiB），
url 必须是 HTTPS fancr.top 或其子域且无凭据、显式端口、查询或 fragment；通过临时文件和 os.replace 原子发布 `updates/t3.json`。
本命令只发布清单，不上传、部署或下载软件。

云电脑版和桌面版必须同版本（T3 Code 两端版本不一致时拒绝工作）：`publish-t3` 和 `publish-t3-desktop`
在另一份已发布清单版本不同时返回 409；换版本用
`publish-t3-pair --version V --sha256 H --size N --url URL --desktop-sha256 H2 --desktop-size N2 --desktop-url URL2`，
两份清单都校验通过后才依次写入。
云电脑安装时由 SYSTEM 写入 T3 Code 托管策略 `C:\Program Files\T3Code\policy.json`
（`{"schemaVersion":1,"organization":"知迭云电脑","limits":{"updates":{"mode":"off"}}}`，关闭自更新）；
已有他人写的策略不动，本次新建而安装失败时撤回，客户确认卸载和管理员确认清理时删除我们写的策略。
控制端安装或打开桌面版前设置用户环境变量 `T3CODE_DISABLE_AUTO_UPDATE=true`（用户已设的值保留），
并在 `~/.t3/userdata/client-settings.json` 没有 language 时补 `"language":"zh"`；桌面版状态返回已装版本供面板比对。

宿主仅限 Windows 已安装、incoming-only 且已绑定的云电脑。SYSTEM 校验大小和 SHA256、配置
ZhidieT3 防火墙，再用当前桌面用户运行 T3；无登录用户时失败，绝不回退 SYSTEM。
按官方 v0.1.13 安装布局生成 shim 和 launchers，拒绝覆盖外来 shim；保留 service.env 其他行与 userdata。
布局和命令核对来源：[官方 install.ps1](https://github.com/pingdotgg/t3code/blob/v0.1.13/scripts/install.ps1)、
[service CLI](https://github.com/pingdotgg/t3code/blob/v0.1.13/apps/server/src/cli/service.ts)、
[pair CLI](https://github.com/pingdotgg/t3code/blob/v0.1.13/apps/server/src/cli/pair.ts)。
status 校正变化的虚拟 IP 并重启服务；卸载依次运行 `t3 service uninstall`、`t3 uninstall --yes`，
按安装时相同的归属规则删除 shim、移除 runtime/launchers 对应行，再由 SYSTEM 删除防火墙和缓存 zip。
普通卸载保留 userdata 和 service.env。重复安装复用匹配的 .install-complete，不重复添加 env 键；防火墙先删后建。
配对标准输出（包括 Token 行）只在 Rust 内存中解析、封装并清零，不写日志或磁盘。

### 批准复审补充：桌面用户、防火墙与客户切换

普通操作同时检查 `get_active_username` 和当前桌面用户令牌；用户名为空、没有令牌或 run_as_user 失败时，
install 的 msg 为「请先登录云电脑桌面后再安装」，pair/status/uninstall 为「请先登录云电脑桌面后再操作」。
T3 命令及用户配置文件写入始终在桌面用户进程内完成；SYSTEM 只处理缓存、任务交接和防火墙。

防火墙以 SYSTEM、CREATE_NO_WINDOW 调用 PowerShell：先 Remove-NetFirewallRule -Name ZhidieT3（不存在则跳过），
再 New-NetFirewallRule，Name/DisplayName 都是 ZhidieT3，Direction Inbound、Action Allow、Protocol TCP、
LocalPort 3773、InterfaceAlias ZhidieLAN、Profile Any、RemoteAddress 100.88.0.0/16。
规则参数依据 [New-NetFirewallRule](https://learn.microsoft.com/en-us/powershell/module/netsecurity/new-netfirewallrule)
和 [Remove-NetFirewallRule](https://learn.microsoft.com/en-us/powershell/module/netsecurity/remove-netfirewallrule) 核对。
Connect 关闭时 T3CODE_HOST 绑定 IPv4 tailnet 地址，不另开 IPv6 规则；开启时仅绑定 127.0.0.1，并删除 ZhidieT3 入站规则。
仅当 `ZHIDIE_T3_NARROW=1` 时，平台任务增加 peers：同客户 Headscale 用户的 IPv4 100.88 节点，排除此云电脑，去重并排序。
控制端提交的 peers 不采用；默认不下发。宿主只接受非空且每项都属于 100.88.0.0/16 的 IPv4 列表，否则回退网段。
TODO：监听进程路径尚未验证，本轮不添加 Program 过滤，须后续真机核验。

t3_owner 迁移时从现有非空 customer 初始化，之后 release/expire 保留它；普通分配、CLI 分配和试用交接只更新 owner。
换客户、回收、租约结束及心跳均不创建清理作业；rotate/kick、移出客户 LAN、客户端本机桥令牌作废和地址簿移除照旧。

安全加固（2026-12-04 审查后）：宿主工作目录在 ZhidieHost 安装目录下的 `t3\`（Program Files，普通用户无法预建），
每次使用前拒绝链接目录并把所有者重置为 SYSTEM；宿主记录最近一次心跳下发的任务号，以桌面用户执行前和交回配对密文前
都核对一次，平台不再下发该任务（换客户、到期或超时）时报「任务已失效」并丢弃密文；
清理时 `.local`、`.local\bin`、`t3.cmd` 任一为链接就不删 shim；控制端的状态和配对链接绑定到发起任务的登录账号。
### ZhidieLAN 地址变化

宿主随现有心跳读取接口别名 `ZhidieLAN` 的当前 IPv4，保存 `zhidie-t3-lan-ip`，
校正已安装 T3 的 service.env；只对仍在运行且监听地址不符的受管 T3，以桌面用户重启并核验监听。
未安装或未运行时只记录地址和环境，不启动服务；没有桌面登录用户时等待下次心跳重试。
Connect 的 SYSTEM 持久化标记存在时保持 `T3CODE_HOST=127.0.0.1`，
同时更新 `ZHIDIE_T3_LAN_HOST`，关闭 Connect 优先读取当前接口地址恢复，绝不绑定 0.0.0.0。
宿主复用设备鉴权的 `POST /zhidie/t3/result` 上报 `{id,token,job:"address",ip}`（含设备签名），
平台只更新 t3_ip 和已有内存任务的 ip，不改变安装/健康/任务状态。
`t3/poll` 的 ip 读取当前 t3_ip；配对密文保持原样，客户端解密、读取卡片及打开链接时，
将浏览器 URL 和桌面版 URL 内嵌的服务器地址按当前 t3_ip 重算，保留令牌和到期时间；查询失败不返回旧链接。

新增只读 `POST /zhidie/t3/lan-ip`（保留现有 privacy-owner 接口）：
Bearer 客户登录，body `{id}`，鉴权同 t3_owner（本人有效租约，拒绝 trial），
返回 `{lan_ip,t3_ip}`；lan_ip 与 device_view 的 lan.ip 同取节点缓存，缺失或非 100.88/16 时为空。
本机桥授权时及开启后每 30 秒查询；拒绝其他 100.88/16 来源时立即触发查询，两次至少间隔 5 秒。
新地址替换 session 的来源限制并下发同名 ZhidieBridge 规则，以 Set-NetFirewallRule 原位更新，
记一条 address_change 审计，令牌不变；查询失败或空地址保持旧的精确 IP，不放宽网段。
云电脑临时离线不再直接撤销桥，以便重入后的新地址被刷新；本机 LAN 断开/IP 改变仍关闭桥，需重新开启授权。

`ZHIDIE_T3_NARROW=1` 时 peers 改为每次心跳从当前节点缓存计算，空闲心跳也返回 `t3:{peers}`，
宿主原位更新已有 ZhidieT3 规则的 RemoteAddress；空或无效列表不改旧规则，不恢复网段。
未开启 NARROW 的既有防火墙策略不变；Connect 开启时仍移除 ZhidieT3 入站规则。

### 按需开启 T3 Connect（0.1.13）

采用方案 A：手机和电脑均使用客户自己的同一个 T3 账号经 T3 Connect 连接，不建立知迭公用账号。
`connect-on` 由 SYSTEM 在宿主安装目录 `t3/connect-active` 保存开启标记（仅含恢复用的局域网 IP，桌面用户只读），移除旧版精确转发及 ZhidieT3 入站规则；
SYSTEM 将现有 service.env 的 T3CODE_HOST 改为 127.0.0.1；桌面用户再次下发环境、重启并核验仅监听回环，再运行 `t3 connect --headless` 登录和关联。
提示沿用 parse_connect_prompt / sealed box；桌面用户进程与 watch_connect 监控登录，等待最多 15 分钟。登录失败仍保留开启标记，需查询原因或关闭恢复。
重装、IP 刷新及重新下发 forced 服务环境均以 SYSTEM 标记为准；service.env 的 ZHIDIE_T3_CONNECT=1 保持回环，ZHIDIE_T3_LAN_HOST 随正常下发 IP 更新。
开启期间平台和宿主均拒绝 `pair`：409/中文原因「手机连接开启中，请在电脑上用同一个 T3 账号经 T3 Connect 连接」；重装可继续，但跳过自动局域网配对。
平台仅为此门禁持久化 t3_connect_active；设备 t3 视图未扩展，作业结果及 connect-status 返回 connect_active 布尔值。平台重启后门禁继续有效。
三个 `connect-*` 动作沿用上述本人有效租约、trial 拒绝、设备限频、心跳派发和一次性密文转发。
登录链接、验证码和账号状态装入 sealed box，另明文回传 connect_active 布尔值供门禁使用；平台不解析登录链接/验证码，也不把它们写入摘要、数据库或日志。

本机安装包源码核对（`resources/server.asar/apps/server/dist/`，行号指打包后的 0.1.13 文件）：

- `server-B8LwMtOy.mjs:111016` 的 `serverLoopbackOrigin` 从实际监听地址构造 origin，111020 拒绝非回环地址；113867 将同一 origin 用于隧道注册与恢复。
- `relayTracing-8JuHPx3H.mjs:7430` 只将 wildcard 地址替换为 127.0.0.1，不能靠在 LAN 监听外补一个回环代理绕过上述证明校验。
- `binCli-C5P4VwmJ.mjs:7489` / 7598 的 `T3CODE_HOST` 是一个 host 字符串，无多地址监听入口。
- 同文件 12991 的输出模板为 `Sign in to T3 Connect. Open on any device:`、缩进的 URL、`Code: <userCode>`、`Waiting for approval. Expires in ...`；13003 无终端时走 headless 授权。
- `WorkflowStore-BPhFw2zX.mjs:91520` / 91546 / 94269：状态在 `<T3 home>/userdata`，密钥文件为 `secrets/<name>.bin`；`relayTracing-8JuHPx3H.mjs:14583` 的 CLI 登录键为 `cloud-cli-oauth-token`，8891 的清理列表列出 Connect 关联状态。
- 桌面 `resources/app.asar/apps/desktop/dist-electron/main.cjs:123659` 使用 `userdata/clerk`；122823 默认存储名为 `clerk-tokens`（即该目录的 `clerk-tokens.json`）。未读取实际 secrets/clerk 文件内容。

回环安全核对：`relayTracing-8JuHPx3H.mjs:5910–5912` 对缺少凭据的普通 HTTP 请求直接拒绝，6195–6242 的 WebSocket 验票据或相同凭据；5860–5872 的 Origin 检查不按来源 IP 放行。
但 `WorkflowStore-BPhFw2zX.mjs:92672–92677` **只信任回环来源的 X-Forwarded-For**；`relayTracing-8JuHPx3H.mjs:6359` 在策略禁止远端客户时豁免回环管理会话的撤销。
这不是普通请求免 token，但存在回环身份信任差异，故按“有任何放宽即弃用”的要求撤下 LAN→回环方案，不能将 LAN 流量伪装成本机。
Connect 关闭时 T3 直接绑定当前 ZhidieLAN IPv4:3773；开启时只监听回环、暂停局域网配对，不创建 portproxy。切换手机连接模式时只精确删除旧版 100.88.*:3773 → 127.0.0.1:3773 转发。
`server-B8LwMtOy.mjs:111016–111025` 从服务实际监听地址构造并校验回环 origin，因此反向 127.0.0.1→LAN 转发也不能使 0.1.13 的 Connect 证明通过。
因此两个入口互斥；不修改 T3 包、不放宽鉴权。本机桥仍由云电脑代理直接请求客户本机 LAN IP:3774/mcp，不经过 T3 的 3773 监听地址。
开启时由 SYSTEM 保存 connect-active 标记，service.env 写入 T3CODE_HOST=127.0.0.1 与 ZHIDIE_T3_LAN_HOST；局域网配对返回 CONNECT_PAIR_PAUSED，ConnectInfo.connect_active 表示所选模式。
客户确认关闭手机连接后执行 unlink → logout → status --json；明确无关联且无登录时跳过，必须确认 desired/authenticated/linked 都为 false。
CLI 即使退出码为 0，也检查“远端未撤销/隧道未停”等警告，返回固定中文原因；不转发原始输出、账号令牌、链接或验证码。
connect-off 清 SYSTEM 开启标记，按当前 LAN IP 恢复服务环境和入站规则；桌面用户解绑、退出后重启并核验局域网独占监听。解绑失败也执行恢复，作业仍如实 failed。
退租停用后的 Connect 会显示「已关闭（未解绑）」。确认 `connect-off` 后，宿主先核验旧关联已撤销，再恢复计划任务和局域网监听。
新增 SyncReturn<String> FFI（Dart 名称）：`mainZhidieT3ConnectOn(id)`、`mainZhidieT3ConnectOff(id)`、`mainZhidieT3ConnectStatus(id)`，空串表示已成功发起作业，否则为中文原因，进度看 `mainZhidieT3Status(id)`。
`mainZhidieT3ConnectInfo(id)` 返回 `{"state":"off|disabled|pending|on|error|unknown","connect_active":false,"account":"","detail":"","checked_ms":0}`；pending 另含 login_url/code（已取得时）。
connect_active 表示宿主是否选择仅回环的 Connect 模式，独立于账号状态/隧道健康；登录失败或超时仍可为 true，执行关闭并清除标记后为 false。
URL/code 仅 pending 时存在，仅控制端账号隔离的内存保存，过期/切号/退出时清除；完成登录后主动发 connect-status 刷新状态。
查询使用 `t3 connect status --json`：只在明确 reachable 时返回 on，缺字段、命令失败或未取得可达结果时返回 unknown。
0.1.13 的该 JSON 只有内部 cloudUserId，没有显示邮箱/名称，因此 account 留空，不把内部 ID 当账号名。
按本次范围未改 Flutter、Web/Native 生成桥，UI 需由界面会话接入上述 FFI。

Codex 桥写入与 bridge-off 使用 `codex_home`。桌面用户取 CODEX_HOME（默认 ~/.codex），写入时将实际绝对路径记录到 `~/zhidie-local/.codex-home`，路径记录经过普通文件及父链核验。
桌面版准备时同时向 HKCU\Environment 补入 T3CODE_TELEMETRY_ENABLED=false、T3CODE_OTEL_SDK_DISABLED=true，保留已有值；启动 t3code:// 前补入本进程环境，修改用户环境后广播 WM_SETTINGCHANGE。不写全局 DO_NOT_TRACK 或遥测策略文件。
待真机验证：桌面用户 unlink/logout/status、旧转发撤除、HKCU/WM_SETTINGCHANGE 及文件占用；旧安装若只有进程级 CODEX_HOME 且没有目录记录，SYSTEM 无法还原该临时变量。0.1.13 的安全 Connect 当前明确不可用。
§6 话术最后新增的原文为：

> 注意：Claude Code / Codex 用的是你自己的账号。停止使用这台云电脑前，请在这里退出登录（如 `claude /logout`、`codex logout`），如需客服协助清理，请先查看清单并确认；我们不会自动删除云电脑数据，也不会替你退出这些账号。

代码模板与本文已同步；计划原件在工作区外，当前沙箱拒绝写入，原件 §6 尚需加入以上一行。
平台测试覆盖客户切换/交接/续期/释放重分配、取消旧管理作业及本机确认、peers 开关和归属、秘密不入库/日志、
孤立设备任务清除、空进度保留摘要和过期限频桶删除。Rust 增加防火墙参数及官方 service status 文本的纯函数测试。

控制端导出 `main_zhidie_t3_start/status/open/prompt` 四个 SyncReturn<String> FFI。
start 要求登录和 `zhidie-lan=Y`，后台每 3 秒轮询，最多 15 分钟；私钥只在工作线程中保存。
status 只含摘要和 has_link；open 在 HKCR 注册 t3code 时使用 App link，否则默认浏览器打开 Pairing URL，随后清零。
prompt 逐字使用 v11 §6 话术，填入状态和 `%USERPROFILE%\.t3`。
按本次文件归属约定未修改 Flutter 或生成桥接文件；由界面会话接入这些 FFI。

验证：平台契约测试与原测试一起运行；Rust 新增 env 合并、配对输出/密封往返、任务名/shim 归属测试。
本地无 Rust 工具链，尚未编译或执行 Rust 测试，仍需 Windows 真机验证服务健康、用户令牌交接和卸载。
上线前由网络会话确认 Headscale autogroup:self 隔离与跨客户 3773 不可达；本次未改网络配置。

回归面：平台文件的数据库迁移、路由/日志、设备视图和心跳新增 T3 字段，为任务交付所必需；
do_assign/do_trial_handover 的 T3 薄钩子仅更新 owner，不触发数据清理；release/expire 保留原截断行为；
`src/zhidie_managed.rs` 只增加心跳钩子，`src/core_main.rs` 只增加独立参数分支，
`src/flutter_ffi.rs` 只增加四个导出，`src/lib.rs` 只注册模块。
其余执行与控制逻辑集中于新文件 `src/zhidie_t3.rs`；没有 T3 任务的原有运行路径保持不变。

## 云电脑本机清理

- 客服可连接已到期、尚未回收的云电脑，在被控端「清除用户数据」扫描、勾选，由操作人确认后删除。客户在云电脑上使用「密钥与隐私」。换租、回收和到期均只处理访问权限。客服台在回收时显示本机清理提醒，清理结果不作为交付条件。
- 被控端在当前 Windows 用户下保存本次扫描的文件快照。确认时核对 Windows SID、租约、扫描代次和有效期，执行逐项核对路径、大小和修改时间，跳过已变化的项目。保留软件登录、浏览器登录、T3 Connect、运行程序和设置。回收站和剪贴板等无法逐项核对的类别标为跳过。
- 被控端本机显式清理使用 `POST /zhidie/cleanup-local`。被控服务携设备身份，提交 `job`、心跳的 `cleanup_epoch`（请求字段 `epoch`）和 `privacy_lease`，获取互斥许可。交付会更新代次，本机确认随之作废。租约可以照常分配。已确认的本机删除停止并释放许可后，被控端的换密回报生效。互斥许可持续到同一作业提交 `finish:true`。心跳通过 `local_cleanup_job` 返回尚未释放的作业，供被控服务取得独占清理句柄后补报结束。
- 客户的 `privacy-clear` 和 `cleanup-run` 均需 `confirm:true`、当前 `privacy_lease` 及最近一次成功扫描的作业号 `scan_id`。个人文件扫描与执行分别使用 `cleanup-scan` 和 `cleanup-run`。执行只接收扫描中可清理的类别。

## 云电脑上的密钥（2026-12-06，基线 744fbac9d）

此节是本轮密钥范围的补充约定：客户可确认清除扫描发现的密钥类别，各软件的提供方登录均保留。
Claude Code / Codex / 反重力、Google 和浏览器的登录文件、登录凭据均不在四个条目内。
清除只接受本次扫描发现的 `ssh_keys`、`git_credentials`、`bridge`、`api_keys` 类别。空列表、重复项、`all`、非字符串及登录类 key 均拒绝。

- `POST /zhidie/t3`：`{id,action:"privacy-scan",pk}` 或 `{id,action:"privacy-clear",pk,keys:["ssh_keys",...]}`，返回 `{job}`。
  鉴权、当前有效租约、禁止试用、每设备每分钟 6 次、单作业互斥和 15 分钟期限沿用 T3。
  密钥作业无需 T3 清单、虚拟局域网或安装 T3；心跳仍通过 `t3` 派发，SYSTEM 只负责交接，桌面用户进程完成密钥操作。
  宿主扫描结果的 `scanned_keys` 只含已发现的类别标识，平台仅在当前作业内存中留存，用于校验清除类别。扫描详情通过 `POST /zhidie/t3/poll {id,job}` 的一次性 `sealed` 返回，由发起控制端解密。
- `POST /zhidie/t3/privacy-log {id}`，客户 Bearer：`{lease_end_ms,entries:[{kind,who,start_ms,end_ms}]}`，按开始时间倒序，最多 1000 条；结束时间可为 null。
  只返回本人设备当前租约，截止时间直接取平台 `lease_until * 1000`（until 已含宽限），不读 end_date。
- `POST /zhidie/t3/privacy-owner {id}`，同一客户 Bearer：`{owner:bool,lease_end_ms}`。
  非本人、试用、过期、解绑或设备不存在均 200 / `{owner:false,lease_end_ms:0}`；未登录仍 401，网络失败仍是请求失败。

`mainZhidiePrivacyScan(id)`、`mainZhidiePrivacyClear(id,keys_json)` 和 `mainZhidiePrivacyResult(id)` 同步返回字符串。`mainZhidiePrivacyLog(id)` 异步查询访问记录。
scan/clear 返回空字符串或中文错误；keys_json 是上述 JSON 数组。Result 从控制端作业状态映射 queued/running 为 running：
`{state:"idle|running|done|failed",action:"privacy-scan|privacy-clear",finished_ms,items:[{key,label,present,detail}],removed:[key],failed:[{key,message}]}`。
成功形状与 privacy-page-contract.md 一致；Log 请求失败返回 `{error:"中文原因"}`，不伪造截止时间或空记录。
部分清除失败时任务传输状态仍为 done，失败项由 failed 表达；存在检查失败时 present=false 配合 failed，不能把失败当作不存在。
清除成功的 items.present=false，removed 表示该条目清除已完成（含原本不存在的幂等成功）；SSH 例外：先检查完全部候选再删，removed 仅在实际删除至少一个时包含 ssh_keys，detail 报实际删除数，部分失败同时列入 failed。
Git detail 仅报数量，API 环境变量仅报变量名，SSH 仅报私钥数量，并将通用 PEM 标为“其他私钥”；错误只含条目/固定原因及可取得的 Windows 错误码。
宿主加密前和控制端解密后均校验 items/removed/failed 的字段、条目白名单和长度；额外字段、错误类型或未知条目拒绝。

主机心跳新增 `privacy_sessions:[{session,lease,peer_id,auth,start_ms,end_ms,ticket}]`；session 和 lease 为 32 位小写十六进制。
auth 为 customer/staff/link/unknown；ticket 仅供 link 匹配现有 otp_h1 的 12 字符前缀，不含票据或密钥。
平台逐条校验类型、时间范围、字符串长度，每次最多处理 20 条；无效记录逐条丢弃，超限部分不处理，响应 `privacy_sessions_dropped` 返回本次格式/数量拒收计数，控制心跳仍成功。
主机每次发送最多 10 条，session 由宿主生成 UUID（不采用对端 ID），异常对端 ID 记为“未知对端”；待确认队列最多 256 条，溢出日志提示并丢最旧条目。
队列和租约代次只在服务进程使用；Windows 持久化到与设备签名密钥同一 SYSTEM 私有目录的 privacy.json，拒绝重解析点及多硬链接，受保护 ACL 仅 SYSTEM 可读写；旧 Config 选项不迁入并删除，桌面 IPC 读写均过滤 zhidie-privacy-sessions / zhidie-privacy-lease。
心跳响应含 `privacy_lease`。数据库触发器在客户切换、租约结束/重新开始、解绑时更换标识；自然到期后同客户重新分配为不限时租约也更换，连续续租不更换；旧会话延迟补报被丢弃。
一次性链接显示“一次性链接（签发人）”；调试密码登录 auth=staff，who 为“调试密码登录”；固定密码登录 auth=customer，who 为“客户账号密码”；其余（临时密码、会话续连）auth=unknown，归入 customer 组，who 为“未识别的登录方式”。kind 保持 staff/link/customer，仅标凭据类型，不将调试密码持有者推断为客服身份。
为兼容契约的三个 kind，未知连接归入 customer 分组，不将自报 peer 名称冒充客服账号；现有协议没有可信客服账号名时不会显示猜测的名字。

主机通过 CredEnumerateW 只复制筛选后的 TargetName 与原 Type，不解引用 CredentialBlob；clear 对同一次枚举所得列表逐项 CredDeleteW。
客户作业核对 SYSTEM 交接的桌面 SID 与会话号及当前进程 SID，不能在 SYSTEM 或其他登录会话删除凭据。
用户 profile 从当前用户令牌的 GetUserProfileDirectoryW 获取，不信任可修改的 USERPROFILE 环境变量。
SSH 仅识别文件头，按句柄删除；profile 内父链固定并拒绝重解析点，bridge 清除复用现有 bridge-off 的 Claude/Codex 清理函数。
API 只枚举 HKCU\\Environment 的四个指定变量名，删除后广播 WM_SETTINGCHANGE，不读变量值，不处理 ~/.config 下的猜测文件；逐级用 REG_OPTION_OPEN_LINK 打开注册表，检测 SymbolicLinkValue/REG_LINK 后拒绝。
不会替运行中的程序抹除其已继承的环境副本；宿主进程意外退出可能使已上报会话保留 end_ms=null。首次取得租约标识前的连接不归入猜测的租约。

privacy 作业由平台绑定 privacy_lease，心跳 t3 和所有进度/结果上报均携带该代次；旧代次、已取消或已终止作业的上报返回 409（作业不存在返回 404）。真实租约代次仅留在服务私有存储，交给桌面进程的是服务绑定代次的作业许可号；宿主执行前核对真实代次，桌面各类删除前和 SSH/API/Git 单项删除前检查服务写入的 privacy-current 许可；新代次或撤销派发后停止旧作业。
privacy 作业启动桌面进程前，宿主必须先用 running 进度认领作业；平台事务写入 privacy_job 后才允许启动。尚未认领的派发可直接取消，认领请求随后返回 409。宿主只有在桌面子进程真正退出后，才以签名心跳 `privacy_idle_job` 确认同名作业空闲。数据库持久化占用，平台重启也不能绕过等待；宿主进程异常终止导致无法确认时，保留阻断并由运维核验，不猜测任务已退出。
换主、回收、租约结束、心跳不发起任何云电脑数据删除；T3 Connect 不再自动解绑。

本机桥在开启/轮换前核实 owner，并持久化 peer 的账号摘要、lease_end_ms 和上次成功确认时间；成功后每 10 分钟再查，临时失败按现有 BRIDGE_RETRY_AFTER（5 分钟）重试。
独立 1 秒检查不受网络请求阻塞：401/403 等非成功响应、owner=false、格式错误或截止时间缺失/0 立即 stop + revoke；网络/5xx 临时故障仅保留到 min(缓存 lease_end_ms, 上次成功确认 + 24 小时)，失败不续期；旧缓存缺成功确认时间则作废。账号摘要改变/退出作废全部有效 peer。
`revoke_peer_lease(peer,reason)` 仅停止客户端桥并作废本地令牌，不排队云电脑清理；审计只附 peer 与原因；租约结束的 off_reason 为“租约已结束，本机桥已关闭”。
账号切换由后台读取现有 access_token 检出，最长约 1 秒；到期、privacy-owner 拒绝、签发失败和旧 cleanup_pending 记录均不触发云电脑清理。令牌监控不执行 bridge-off，普通 T3 请求前也不顺带清理。客户主动确认作废令牌、关闭全部桥或 bridge-off 时，才可清理云电脑桥配置；清理失败须再次由人触发重试。

新增 Rust 测试：`zhidie_privacy_keys_and_shared_git_filter`、`zhidie_privacy_scan_has_no_contents_or_logins`、`zhidie_privacy_clear_rejects_junctions`、
`zhidie_bridge_lease_owner_and_offline_deadline`、`zhidie_bridge_lease_account_change_revokes_all`。两项租约测试验证作废决策，真实监听/凭据删除仍须 Windows 验证。
新增平台测试：`test_zhidie_privacy_jobs_keys_and_owner`、`test_zhidie_privacy_log_current_lease_and_customer`、
`test_zhidie_privacy_heartbeat_validation_and_link_issuer`、`test_zhidie_bridge_lease_owner_false_does_not_leak_deadline`。
本轮验证：完整平台 unittest 153 项通过（122.408 秒）；未运行 cargo/代码生成/提交。Rust 已逐行核对类型、所有权、平台门控和 Win32 ABI，本机未安装 Rust 工具链，不能代替实际编译。
回归面：zhidie_t3.rs 的作业识别/桌面交接/确认清理/桥开启与轮换，均为本功能所需；zhidie_managed.rs 与 connection.rs 仅增加连接上报；
flutter_ffi.rs 只新增四个导出；zhidie_bridge.rs 区分人工确认与租约自动作废，取消后台云端清理；平台仅数据库迁移/记录存取、心跳和 T3 入口/结果摘要分支。
未改 hs*/lan_*、own_lan_address、lan_join、cmd_lan、策略渲染、do_assign/do_trial_handover、LAN_POLICY_ERROR 或 health；未触及 Flutter、client.rs、zhidie.rs、zhidie_lan.rs。

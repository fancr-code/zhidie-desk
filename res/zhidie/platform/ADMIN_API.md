# 知迭平台 ⇄ 云电脑客服台 联动接口（平台已实现）

状态：2026-12-04，平台管理接口、租期自动到期、客户调试开关和被控端本地截止已实现。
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
- 请求/响应都是 JSON（UTF-8）。成功 `200 {...}`；失败 `4xx/5xx {"error": "中文说明"}`。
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
    "lan": {"online": true, "ip": "100.88.0.5"}          // 没进局域网时为 null
}]}
```
在线 = 15 分钟内有心跳（与 CLI `devices` 一致）。
不返回设备 token、连接 hash、salt 或调试 h1。Headscale 暂时不可达时列表仍可用，`lan` 为 null。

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

## 6. 客户调试开关（已实现）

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

## 7. 被控端协议与本地截止（已实现）

- `POST /zhidie/heartbeat {id,token,salt}`，salt 使用登录挑战的有效固定密码 salt。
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

# 知迭平台 ⇄ 云电脑客服台 联动接口（预留，未实现）

状态：2026-12-03 定稿的接口约定。用户要求先把接口留好，等知迭软件做完再正式实现，
所以这里只是约定，平台和客服台都还没有这些代码。实现时以本文为准，改动先改本文。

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

- 路由前缀 `/zhidie/admin/`，只接受 `client_address == 127.0.0.1` 的请求
  （经 HK 入口来的请求源地址是 10.66.0.2，一律 403）。
- 另需请求头 `Authorization: Bearer <令牌>`；令牌在 `/etc/zhidie/platform-admin.token`，
  `root:cloudpc 0640`。比较用 `hmac.compare_digest`。
- r1 的 Caddy 也不转发 `/zhidie/admin/*`（纵深防御，改 `Caddyfile.r1` 时一并加上）。
- 请求/响应都是 JSON（UTF-8）。成功 `200 {...}`；失败 `4xx/5xx {"error": "中文说明"}`。
- 所有写操作幂等：同样的请求重复发，结果一样。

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
    "rotate_pending": false,
    "lan": {"online": true, "ip": "100.88.0.5"}          // 没进局域网时为 null
}]}
```
在线 = 15 分钟内有心跳（与 CLI `devices` 一致）。

### 4.3 设定设备的目标状态（核心）
`POST /zhidie/admin/device/state`
```json
{"id": "49124750", "state": "assigned", "customer": "kh1023", "expire": "2026-12-31"}
{"id": "49124750", "state": "expired",  "customer": "kh1023"}
{"id": "49124750", "state": "free"}
→ {"ok": true, "changed": true, "device": {...同 4.2 的一项...}}
```
语义（平台按当前状态做最少的动作）：
- `assigned`：等同 CLI `assign <id> <customer> --expire <expire>`。换了客户时旧客户地址簿移除、
  退出局域网、换密码；从 `expired` 恢复时地址簿标签改回 `到期:<expire>` 并写回当前密码 hash
  （置灰期间已换过密码，客户保存的旧密码不需要，地址簿里的 hash 就是新的）。
- `expired`：等同 CLI `expire`（置灰 `已到期`、清 hash、退出局域网、换密码）。已是 expired 则不动。
- `free`：等同 CLI `release`（地址簿移除、退出局域网、换密码）。已是 free 则不动。
- `expire` 是最后可用日（客户端按此日之后置灰）。客服台传订单的 `end_date`。
- 设备不存在 → 404；客户账号不存在 → 400。

### 4.4 改设备显示名
`POST /zhidie/admin/device/rename` `{"id": "...", "name": "..."}` → `{"ok": true}`
（同步改地址簿里的 alias。）

### 4.5 解除绑定
`POST /zhidie/admin/device/revoke` `{"id": "..."}` → `{"ok": true}`
设备置 `revoked`（心跳时客户端收到 revoked 后停用托管），并按 `free` 处理地址簿和局域网。
虚拟机报废、换系统重装前用。

### 4.6 客户账号
- `POST /zhidie/admin/users` `{"username": "kh1023", "note": "客服台客户#1023"}`
  → `{"username": "kh1023", "password": "随机 10 位", "created": true}`；已存在 → `409`。
- `POST /zhidie/admin/users/reset` `{"username": "kh1023"}` → `{"password": "..."}`
- `GET /zhidie/admin/users?username=kh1023` → `{"exists": true, "devices": ["49124750"]}`

初始/重置密码只在响应里出现一次，平台和客服台都不保存明文。
平台通过 rustdesk-api 管理接口（`zhidie-ops` 账号）建号和改密码，具体端点实现时核对 v2.7。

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

## 6. 待定（实现前问用户）

- 到期后多久置灰换密码（默认到期日次日 0 点，宽限 0 小时）。
- 账号命名规则（默认 `kh<客户编号>`）。

# hbbs patches for 知迭 (r1)

r1 runs lejianwen/rustdesk-server **v0.1.2** (prints `hbbs 1.1.14`), a static musl build.

## relay-login.patch: relay only for logged-in users connecting to our devices

P2P stays open to everyone. The relay is allowed only when both of these hold:
- the target ID is one of our bound devices, read from `RELAY_BOUND_IDS_FILE` (default `/etc/zhidie/cloudpc-ids.txt`, one ID per line);
- the controller sends a valid rustdesk-api JWT (`access_token`). The JWT is checked with `RUSTDESK_API_JWT_KEY`, which must equal rustdesk-api's `jwt.key`.

The patch is off unless `RELAY_MUST_LOGIN=Y` is set in `/etc/zhidie/hbbs.env`.
When login is required, a missing JWT key causes all non-grant relay requests to be refused.

The refusal text says why. The UI matches on the prefix:

| Case | Text starts with |
|---|---|
| Target is not a bound device | `无法直连：` |
| Bound device, controller not logged in | `直连失败：` |
| Bound device, token expired or invalid | `登录已过期：` |
| Bound device, but hbbs has no JWT key (server misconfiguration) | `中继暂不可用：` (no special UI; shown as a plain error) |

How each relay path is refused:
- **PunchHole / FetchLocalAddr:** hbbs sends an empty `relay_server` and never forces SYMMETRIC.
- **RequestRelay:** it is not forwarded; the controller gets `RelayResponse.refuse_reason`.
- **RelayResponse from the controlled side:** it is dropped if hbbs refused that controller's address in the last 120 s. The controller gets `PunchHoleResponse.other_failure` instead, so it never learns the relay uuid.

The ID file:
- hbbs checks it again at most every 10 s and reloads it when its mtime changes. A failed read keeps the previous list.
- If the file has never been loaded, any target counts as bound; login is still required. This stops a missing file from cutting off all relay.
- `relay-ids-sync.sh` (with its service and timer units, kept in the private repo fancr-code/zhidie-platform under `hbbs-sync/`), run by the `zhidie-relay-ids` timer every 60 s, fills it from the platform's `GET http://10.66.0.1:21120/zhidie/relay-ids`. The request sends `Bearer` with the contents of `/etc/zhidie/relay-ids.token`, which must be identical on r1 and the support server.
- The sync keeps the old list when the fetch fails (401/404/503/timeout) or when it returns empty while the old list was not empty.

One-time links: a token starting with `zg1.` is a relay grant from the platform, not a login. Format and test vector: `one-time-link-contract.md` §1.
- hbbs accepts it instead of a login only when all of these hold: the HMAC matches, `e` has not passed, `p` equals this connection's target ID, and the target is bound. Anything else gets the `直连失败：` refusal.
- The key comes from `RELAY_GRANT_KEY_FILE`, default `/etc/zhidie/relay-grant.key`. It is one line of standard base64, and the 32 decoded bytes are the HMAC key. It must be identical on r1 and the support server.
- If the key file is missing or invalid, every `zg1.` token is refused. The log shows this at startup as `loaded=no`.
- Within its 5 minutes, one grant can be reused for the same target. The one-time password on the controlled side is what makes the link single-use.

**Known limit:** hbbr itself has no login check. Two clients that both know a uuid can still pair there. A customer's device is only told a uuid by hbbs, so it cannot be reached this way. What remains exposed is relay bandwidth used by two cooperating clients.

## Build (never on sg1 or the support server)

Normally: run the manual **zhidie hbbs** workflow (`.github/workflows/zhidie-hbbs.yml`) on the branch with the patch. It runs the relay-gate unit test, builds, and uploads `hbbs` plus `hbbs.md5` as the `zhidie-hbbs` artifact. Check the md5 again on r1 after copying.

By hand, on any Debian x86_64 machine with rustup, musl-tools and swap (hk2 is retired):

```sh
git clone --depth 1 --branch v0.1.2 --recurse-submodules --shallow-submodules \
  https://github.com/lejianwen/rustdesk-server.git hbbs-src
cd hbbs-src && git apply /path/to/relay-login.patch
CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 CC_x86_64_unknown_linux_musl=musl-gcc \
  cargo build --release --bin hbbs --target x86_64-unknown-linux-musl -j2
```

## Deploy and roll back on r1

**Deploy:**
1. `cp /opt/rustdesk-server/hbbs /opt/rustdesk-server/hbbs.v0.1.2-stock`
2. Install the new binary.
3. Install `hbbs-sync/relay-ids-sync.sh` from the private repo as `/usr/local/sbin/zhidie-relay-ids-sync`, plus the service and timer units.
4. Write the token file.
5. Set `RELAY_MUST_LOGIN=Y` in `/etc/zhidie/hbbs.env`.
6. `systemctl restart rustdesk-hbbs`

**Roll back:** copy `hbbs.v0.1.2-stock` back and restart. Alternatively, keep the binary, set `RELAY_MUST_LOGIN=N` and restart.

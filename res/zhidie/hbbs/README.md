# hbbs patches for 知迭 (r1)

r1 runs lejianwen/rustdesk-server **v0.1.2** (prints `hbbs 1.1.14`), static musl build.

## relay-login.patch

The relay is for logged-in users only; P2P stays open to everyone. Off unless `RELAY_MUST_LOGIN=Y` is set in `/etc/zhidie/hbbs.env`.

The token is the client's rustdesk-api JWT (`access_token`). It is checked with `RUSTDESK_API_JWT_KEY`, which must equal rustdesk-api's `jwt.key`.

What hbbs does for a controller without a valid token:
- **PunchHole / FetchLocalAddr:** sends an empty `relay_server` and never forces SYMMETRIC.
- **RequestRelay:** not forwarded to the controlled side. The controller gets `RelayResponse.refuse_reason`.
- **RelayResponse from the controlled side:** hbbs remembers which controller addresses were denied for 120 s. A response for one of those is dropped. The controller gets `PunchHoleResponse.other_failure` instead, so it never learns the relay uuid.

Every refusal carries the same text, starting with `直连失败：`. The client matches that prefix to show its login prompt.

**Known limit:** hbbr itself has no login check. Two clients that both know a uuid can still pair there. A customer's device is only told a uuid by hbbs, so it cannot be reached this way. The exposure is relay bandwidth used by two cooperating clients.

## Build (never on sg1 or the support server)

Run on hk2 or any Debian x86_64 machine with rustup, musl-tools and swap:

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
3. Add `RELAY_MUST_LOGIN=Y` to `/etc/zhidie/hbbs.env`.
4. `systemctl restart rustdesk-hbbs`

**Roll back:**
1. Copy `hbbs.v0.1.2-stock` back.
2. Remove `RELAY_MUST_LOGIN` from `/etc/zhidie/hbbs.env`.
3. Restart.

**Soft roll back** (keep the new binary): set `RELAY_MUST_LOGIN=N` and restart.

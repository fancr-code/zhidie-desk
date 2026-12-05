#!/usr/bin/python3
"""DMIT: check service health and traffic, persist active alerts and journal transitions.

Run once per minute. MONITOR_RATE_BPS sets the bandwidth limit in bits/s (default 80000000).
Only fetch health/traffic endpoints; notifications stay in the local alerts file and journal.
"""
import concurrent.futures
import json
import math
import os
import socket
import sys
import time
import urllib.error
import urllib.request

OUT = "/etc/zhidie/www/alerts"
STATE = "/var/lib/zhidie/monitor-state.json"
TIMEOUT = 8
OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))
HTTP_CHECKS = (
    ("http:platform", "平台", "https://rdapi.fancr.top/zhidie/health", 500),
    ("http:headscale", "Headscale", "https://hs.fancr.top/health", 200),
    ("http:derp", "DERP", "https://derp.fancr.top/derp/probe", 200),
    ("http:downloads", "下载站", "https://dl.fancr.top/", 500),
) + tuple(
    (f"http:{relay}:{path}", f"{relay} {title}",
     f"https://{relay}.fancr.top/zhidie/{path}", 200)
    for relay in ("relay", "relay-sg", "relay-dmit", "relay-dmitd")
    for path, title in (("probe", "探测"), ("backleg", "回程"))
)
TCP_CHECKS = (
    ("tcp:rd:21116", "ID 服务 TCP 21116", "rd.fancr.top", 21116),
    ("tcp:relay:21117", "relay TCP 21117", "relay.fancr.top", 21117),
    ("tcp:relay-dmitd:21117", "relay-dmitd TCP 21117", "relay-dmitd.fancr.top", 21117),
)


def http_status(url):
    try:
        with OPENER.open(url, timeout=TIMEOUT) as response:
            return response.status
    except urllib.error.HTTPError as err:
        err.close()
        return err.code


def backleg_value(url):
    try:
        with OPENER.open(url, timeout=TIMEOUT) as response:
            return float(response.read(32).decode().strip())
    except urllib.error.HTTPError as err:
        err.close()
        return None if err.code == 404 else -1.0


def tcp_online(host, port):
    with socket.create_connection((host, port), timeout=TIMEOUT):
        return True


def read_json(path):
    with open(path, encoding="utf-8") as f:
        data = json.load(f)
    if not isinstance(data, dict):
        raise ValueError("expected a JSON object")
    return data


def fetch_traffic(url):
    with OPENER.open(url, timeout=TIMEOUT) as response:
        data = json.load(response)
    if not isinstance(data, dict):
        raise ValueError("expected a traffic JSON object")
    return data


def number(value):
    if isinstance(value, (int, float)) and math.isfinite(value) and value >= 0:
        return value
    return None


def reconcile_alerts(current, previous, now):
    old = {alert["key"]: alert for alert in previous}
    alerts = []
    changes = []
    for alert in current:
        prior = old.pop(alert["key"], None)
        alerts.append(dict(alert, since=prior["since"] if prior else now))
        if prior is None:
            changes.append(f"新增 [{alert['level']}] {alert['title']}")
        elif prior["level"] != alert["level"]:
            changes.append(f"级别变更 [{alert['level']}] {alert['title']}")
    for alert in old.values():
        changes.append(f"恢复 {alert['title']}")
    return alerts, changes


def evaluate(health, traffic, previous, now, rate_bps=80000000):
    current = []
    counts = {}
    seen = {}
    previous_counts = previous.get("counts", {})
    previous_seen = previous.get("seen", {})

    def add(key, level, title):
        current.append({"key": key, "level": level, "title": title})

    def streak(key, exceeded, title, need=3, level="warn", fresh=True):
        count = previous_counts.get(key, 0)
        if not exceeded:
            count = 0
        elif fresh:
            count = min(count + 1, need)
        counts[key] = count
        if count >= need:
            add(key, level, title)

    for key, title, _, expected in HTTP_CHECKS:
        status = health.get(key)
        if key.endswith(":backleg"):
            if status is None:
                streak(key, True, f"{title}未知", need=2)
            else:
                streak(key, status < 0 or status >= 1500, f"{title}中断", need=2, level="crit")
        else:
            failed = status is None or not (status < 500 if expected == 500 else status == expected)
            streak(key, failed, f"{title}检查失败", need=2, level="crit")
    for key, title, _, _ in TCP_CHECKS:
        streak(key, not health.get(key), f"{title}连接失败", need=2, level="crit")

    for name in ("r1", "sg1", "dmit"):
        sample = traffic.get(name)
        if sample is None:
            add(f"traffic:{name}", "warn", f"{name} 流量数据读取失败")
        sample = sample or {}
        seen[name] = sample.get("updated")
        fresh = seen[name] != previous_seen.get(name)
        if name == "dmit":
            quota = number(sample.get("quota_used"))
            if quota is not None and quota >= 0.80:
                critical = quota >= 0.95
                add("quota:dmit", "crit" if critical else "warn",
                    f"DMIT 月流量已用至少 {95 if critical else 80}%")
        load = number(sample.get("load1"))
        cpus = number(sample.get("cpus"))
        streak(f"load:{name}", load is not None and cpus is not None and cpus > 0
               and load / cpus > 0.9, f"{name} 每核负载连续三次超过 0.9", fresh=fresh)
        rate = sample.get("rate")
        rates = [number(rate.get(k)) for k in ("rx_bps", "tx_bps")] if isinstance(rate, dict) else []
        streak(f"rate:{name}", any(value is not None and value > rate_bps for value in rates),
               f"{name} 带宽使用连续三次超限", fresh=fresh)

    alerts, changes = reconcile_alerts(current, previous.get("alerts", []), now)
    return ({"counts": counts, "seen": seen, "alerts": alerts},
            {"updated": now, "alerts": alerts}, changes)


def atomic_json(path, data):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path + ".tmp", "w", encoding="utf-8") as f:
        json.dump(data, f, ensure_ascii=False)
    os.chmod(path + ".tmp", 0o644)
    os.replace(path + ".tmp", path)


def main():
    rate_bps = float(os.environ.get("MONITOR_RATE_BPS", "80000000"))
    if not math.isfinite(rate_bps) or rate_bps <= 0:
        raise ValueError("MONITOR_RATE_BPS must be positive and finite")
    try:
        previous = read_json(STATE)
    except FileNotFoundError:
        previous = {}
    except (OSError, ValueError) as err:
        print(f"failed to read monitor state: {err}", file=sys.stderr)
        previous = {}

    jobs = {key: (backleg_value if key.endswith(":backleg") else http_status, (url,))
            for key, _, url, _ in HTTP_CHECKS}
    jobs.update({key: (tcp_online, (host, port)) for key, _, host, port in TCP_CHECKS})
    jobs.update({
        "traffic:r1": (fetch_traffic, ("https://relay.fancr.top/zhidie/traffic",)),
        "traffic:sg1": (fetch_traffic, ("https://relay-sg.fancr.top/zhidie/traffic",)),
        "traffic:dmit": (read_json, ("/etc/zhidie/www/traffic",)),
    })
    results = {}
    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as executor:
        futures = {executor.submit(func, *args): key for key, (func, args) in jobs.items()}
        for future in concurrent.futures.as_completed(futures):
            key = futures[future]
            try:
                results[key] = future.result()
            except Exception as err:
                print(f"{key}: {err}", file=sys.stderr)
                results[key] = None
    traffic = {name: results[f"traffic:{name}"] for name in ("r1", "sg1", "dmit")}
    state, data, changes = evaluate(results, traffic, previous, int(time.time()), rate_bps)
    atomic_json(OUT, data)
    atomic_json(STATE, state)
    for change in changes:
        print(change, flush=True)


if __name__ == "__main__":
    main()

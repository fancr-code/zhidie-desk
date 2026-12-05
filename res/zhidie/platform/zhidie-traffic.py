#!/usr/bin/python3
"""Relay servers (r1, sg1, DMIT): write this month's and today's interface traffic, from vnstat, to
/etc/zhidie/www/traffic for the platform and DMIT monitor. Settings come from /etc/zhidie/traffic.env:
TRAFFIC_NAME, TRAFFIC_IFACE (default eth0), TRAFFIC_QUOTA_BYTES (0 = no quota; the provider counts
rx + tx against it). Include load, CPU count and interface rates in bits/s since the last run;
save counters in /var/lib/zhidie/traffic-last.json. Rates are null on first run or counter reset."""
import json
import os
import subprocess
import sys
import time

OUT = "/etc/zhidie/www/traffic"
LAST = "/var/lib/zhidie/traffic-last.json"


def vnstat(iface, mode):
    out = subprocess.run(
        ["vnstat", "--json", mode, "1", "-i", iface],
        check=True, capture_output=True, text=True,
    ).stdout
    rows = json.loads(out)["interfaces"][0]["traffic"][{"m": "month", "d": "day"}[mode]]
    return rows[-1] if rows else {"rx": 0, "tx": 0, "date": {}}


def interface_rate(iface, now):
    with open("/proc/net/dev") as f:
        for line in f:
            name, sep, values = line.partition(":")
            if sep and name.strip() == iface:
                fields = values.split()
                current = {"iface": iface, "updated": now,
                           "rx": int(fields[0]), "tx": int(fields[8])}
                break
        else:
            raise ValueError(f"interface {iface!r} missing from /proc/net/dev")
    rate = None
    try:
        with open(LAST) as f:
            previous = json.load(f)
        elapsed = now - previous["updated"]
        if (previous["iface"] == iface and elapsed > 0
                and all(current[k] >= previous[k] for k in ("rx", "tx"))):
            rate = {f"{k}_bps": (current[k] - previous[k]) * 8 / elapsed
                    for k in ("rx", "tx")}
    except FileNotFoundError:
        pass
    except (OSError, ValueError, KeyError, TypeError) as err:
        print(f"failed to read previous traffic counters: {err}", file=sys.stderr)
    os.makedirs(os.path.dirname(LAST), exist_ok=True)
    with open(LAST + ".tmp", "w") as f:
        json.dump(current, f)
    os.replace(LAST + ".tmp", LAST)
    return rate


def main():
    iface = os.environ.get("TRAFFIC_IFACE", "eth0")
    month = vnstat(iface, "m")
    day = vnstat(iface, "d")
    quota = int(os.environ.get("TRAFFIC_QUOTA_BYTES", "0") or 0)
    now = time.time()
    with open("/proc/loadavg") as f:
        load1 = float(f.read().split()[0])
    data = {
        "name": os.environ.get("TRAFFIC_NAME", os.uname().nodename),
        "iface": iface,
        "updated": int(now),
        "month": {"date": month.get("date", {}), "rx": month["rx"], "tx": month["tx"],
                  "total": month["rx"] + month["tx"]},
        "today": {"date": day.get("date", {}), "rx": day["rx"], "tx": day["tx"],
                  "total": day["rx"] + day["tx"]},
        "quota_bytes": quota or None,
        "quota_used": round((month["rx"] + month["tx"]) / quota, 4) if quota else None,
        "load1": load1,
        "cpus": os.cpu_count(),
        "rate": interface_rate(iface, now),
    }
    tmp = OUT + ".tmp"
    with open(tmp, "w") as f:
        json.dump(data, f)
    os.chmod(tmp, 0o644)
    os.replace(tmp, OUT)


if __name__ == "__main__":
    main()

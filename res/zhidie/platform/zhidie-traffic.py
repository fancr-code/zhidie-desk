#!/usr/bin/python3
"""Relay servers (r1, sg1, DMIT): write this month's and today's interface traffic, from vnstat, to
/etc/zhidie/www/traffic for the platform. Caddy serves it at /zhidie/traffic to the support server
only. Settings come from /etc/zhidie/traffic.env: TRAFFIC_NAME, TRAFFIC_IFACE (default eth0),
TRAFFIC_QUOTA_BYTES (0 = no quota; the provider counts rx + tx against it)."""
import json
import os
import subprocess
import time

OUT = "/etc/zhidie/www/traffic"


def vnstat(iface, mode):
    out = subprocess.run(
        ["vnstat", "--json", mode, "1", "-i", iface],
        check=True, capture_output=True, text=True,
    ).stdout
    rows = json.loads(out)["interfaces"][0]["traffic"][{"m": "month", "d": "day"}[mode]]
    return rows[-1] if rows else {"rx": 0, "tx": 0, "date": {}}


def main():
    iface = os.environ.get("TRAFFIC_IFACE", "eth0")
    month = vnstat(iface, "m")
    day = vnstat(iface, "d")
    quota = int(os.environ.get("TRAFFIC_QUOTA_BYTES", "0") or 0)
    data = {
        "name": os.environ.get("TRAFFIC_NAME", os.uname().nodename),
        "iface": iface,
        "updated": int(time.time()),
        "month": {"date": month.get("date", {}), "rx": month["rx"], "tx": month["tx"],
                  "total": month["rx"] + month["tx"]},
        "today": {"date": day.get("date", {}), "rx": day["rx"], "tx": day["tx"],
                  "total": day["rx"] + day["tx"]},
        "quota_bytes": quota or None,
        "quota_used": round((month["rx"] + month["tx"]) / quota, 4) if quota else None,
    }
    tmp = OUT + ".tmp"
    with open(tmp, "w") as f:
        json.dump(data, f)
    os.chmod(tmp, 0o644)
    os.replace(tmp, OUT)


if __name__ == "__main__":
    main()

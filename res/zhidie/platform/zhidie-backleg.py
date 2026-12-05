#!/usr/bin/python3
"""Relay servers: measure the back half of each relay route (this server -> the cloud PCs) and write
it to /etc/zhidie/www/backleg-<route>, which Caddy serves as /zhidie/backleg on that route's site.
Clients add it to their own probe of the front half, so routes are ranked end to end.

/etc/zhidie/backleg.conf, one route per line: <route> <host:port> [<extra>]
  route   site name without .fancr.top (relay, relay-sg, relay-dmit, relay-dmitd)
  host    where this route's relay traffic goes next: the cloud PC for a route ending at a local hbbr,
          sg1 for an entry that forwards to sg1's hbbr
  extra   ms to add, or the URL of the next hop's own /zhidie/backleg (e.g. sg1's)
The value is the median TCP connect time of 5 tries, plus 300 ms per failed try (loss makes a route
not smooth), plus extra; 1500 when fewer than 3 tries or the extra URL fail, the penalty clients give
a failed probe."""
import math
import os
import socket
import statistics
import sys
import time
import urllib.request

CONF = "/etc/zhidie/backleg.conf"
OUT = "/etc/zhidie/www/backleg-{}"
UNREACHABLE = 1500
PER_FAILURE = 300


def connect_ms(target):
    host, port = target.rsplit(":", 1)
    times = []
    for _ in range(5):
        start = time.monotonic()
        try:
            with socket.create_connection((host, int(port)), timeout=2):
                times.append((time.monotonic() - start) * 1000)
        except OSError:
            pass
        time.sleep(0.2)
    if len(times) < 3:
        return None
    return statistics.median(times) + PER_FAILURE * (5 - len(times))


def extra_ms(extra):
    if not extra:
        return 0.0
    try:
        if extra.startswith("https://"):
            with urllib.request.urlopen(extra, timeout=5) as response:
                value = float(response.read(32).decode().strip())
        else:
            value = float(extra)
    except (OSError, ValueError):
        return None
    return value if math.isfinite(value) and 0 <= value <= 5000 else None


def write(route, value):
    path = OUT.format(route)
    with open(path + ".tmp", "w") as f:
        f.write(str(value))
    os.chmod(path + ".tmp", 0o644)
    os.replace(path + ".tmp", path)


def main():
    with open(CONF) as f:
        lines = [line.split() for line in f if line.strip() and not line.startswith("#")]
    for fields in lines:
        route = fields[0]
        if not route.replace("-", "").isalnum():
            print(f"skipping bad route name {route!r}", file=sys.stderr)
            continue
        try:
            ms = connect_ms(fields[1])
            added = extra_ms(fields[2] if len(fields) > 2 else "")
        except (IndexError, ValueError) as err:
            print(f"bad line for {route}: {err}", file=sys.stderr)
            ms = added = None
        write(route, UNREACHABLE if ms is None or added is None else round(ms + added))


if __name__ == "__main__":
    main()

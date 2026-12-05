#!/usr/bin/python3
"""Relay servers: measure the back half of each relay route (this server -> the cloud PCs) and write
it to /etc/zhidie/www/backleg-<route>, which Caddy serves as /zhidie/backleg on that route's site.
Clients add it to their own probe of the front half, so routes are ranked end to end.

/etc/zhidie/backleg.conf, one route per line: <route> <host:port[,host:port,...]> [<extra>]
  route   site name without .fancr.top (relay, relay-sg, relay-dmit, relay-dmitd)
  host    comma-separated targets: cloud PCs for a route ending at a local hbbr,
          or next hops such as sg1 for an entry that forwards to sg1's hbbr;
          prefix a local health target with ! (e.g. !127.0.0.1:21119) to require it
  extra   ms to add, or the URL of the next hop's own /zhidie/backleg (e.g. sg1's)
Each target needs at least 3 successful TCP connects out of 5 tries; its value is the median connect
time plus 300 ms per failed try. The route value is the median of reachable targets, plus extra.
Required targets are excluded from the median; fewer than 3 successes on any one of them means
1500 (entry down), even if the other targets or an extra URL would otherwise mean unknown.
Without an extra URL, no reachable targets means unknown: delete the output file so Caddy returns
404, which clients count as 0. With an extra URL, no reachable next hops means 1500 (route down).
An extra URL returning 404 also means unknown; its other failures mean 1500."""
import math
import os
import socket
import statistics
import sys
import time
import urllib.error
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
        if extra.startswith(("http://", "https://")):
            with urllib.request.urlopen(extra, timeout=5) as response:
                value = float(response.read(32).decode().strip())
        else:
            value = float(extra)
    except urllib.error.HTTPError as err:
        if err.code == 404:
            raise
        return None
    except (OSError, ValueError):
        return None
    return value if math.isfinite(value) and 0 <= value <= 5000 else None


def write(route, value):
    path = OUT.format(route)
    if value is None:
        try:
            os.unlink(path)
        except FileNotFoundError:
            pass
        return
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
            extra = fields[2] if len(fields) > 2 else ""
            times = []
            required_down = False
            for target in fields[1].split(","):
                required = target.startswith("!")
                ms = connect_ms(target[1:] if required else target)
                if required:
                    required_down |= ms is None
                elif ms is not None:
                    times.append(ms)
            if required_down:
                value = UNREACHABLE
            elif not times:
                value = UNREACHABLE if extra.startswith(("http://", "https://")) else None
            else:
                added = extra_ms(extra)
                value = UNREACHABLE if added is None else round(statistics.median(times) + added)
        except urllib.error.HTTPError:
            value = None
        except (IndexError, ValueError) as err:
            print(f"bad line for {route}: {err}", file=sys.stderr)
            value = UNREACHABLE
        try:
            write(route, value)
        except OSError as err:
            print(f"failed to write {route}: {err}", file=sys.stderr)


if __name__ == "__main__":
    main()

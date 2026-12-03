"""Apply the 知迭云电脑 brand to the source tree right before a CI build.

Icons and Windows version-info strings are swapped in here instead of being committed,
so the branch's own diff against upstream stays small and upstream merges stay clean.
Run from the repository root:  python res/zhidie/apply_brand.py [--host]

--host builds 知迭云电脑被控端 for the platform's cloud PCs: brand-host.json replaces brand.json
(incoming only, platform binding, its own APP_NAME, install dir and service).
"""
import os
import re
import shutil
import sys

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
ICONS = os.path.join(ROOT, "res", "zhidie", "icons")

HOST = "--host" in sys.argv[1:]
DISPLAY_NAME = "知迭云电脑被控端" if HOST else "知迭云电脑"
COMPANY = "杭州知迭智能有限公司"
ASCII_NAME = "Zhidie Cloud PC Host" if HOST else "Zhidie Cloud PC"
COPYRIGHT = "Copyright (C) 2026 Hangzhou Zhidie Intelligence Co., Ltd. Based on RustDesk (AGPL-3.0)."

COPIES = {
    "icon.ico": ["res/icon.ico", "flutter/windows/runner/resources/app_icon.ico"],
    "tray-icon.ico": ["res/tray-icon.ico"],
    "icon.png": ["res/icon.png", "flutter/assets/icon.png"],
    "../icon.svg": ["flutter/assets/icon.svg"],
    "32x32.png": ["res/32x32.png"],
    "64x64.png": ["res/64x64.png"],
    "128x128.png": ["res/128x128.png"],
    "128x128@2x.png": ["res/128x128@2x.png"],
    "mac-icon.png": ["res/mac-icon.png"],
}


def rel(p):
    return os.path.join(ROOT, *p.split("/"))


def patch(path, pairs, encoding="utf-8"):
    with open(path, encoding=encoding) as f:
        s = f.read()
    for pattern, repl in pairs:
        s, n = re.subn(pattern, repl, s, flags=re.M)
        if n == 0:
            raise SystemExit(f"apply_brand: pattern not found in {path}: {pattern}")
    with open(path, "w", encoding=encoding, newline="") as f:
        f.write(s)


def main() -> int:
    if HOST:
        shutil.copyfile(rel("res/zhidie/brand-host.json"), rel("res/zhidie/brand.json"))
    for src, dsts in COPIES.items():
        for dst in dsts:
            shutil.copyfile(os.path.join(ICONS, src), rel(dst))

    rc = rel("flutter/windows/runner/Runner.rc")
    patch(rc, [
        (r'VALUE "CompanyName", ".*?"', f'VALUE "CompanyName", "{COMPANY}"'),
        (r'VALUE "FileDescription", ".*?"', f'VALUE "FileDescription", "{DISPLAY_NAME}"'),
        (r'VALUE "LegalCopyright", ".*?"', f'VALUE "LegalCopyright", "{COPYRIGHT}"'),
        (r'VALUE "ProductName", ".*?"', f'VALUE "ProductName", "{DISPLAY_NAME}"'),
    ])

    patch(rel("Cargo.toml"), [
        (r'^LegalCopyright = ".*"$', f'LegalCopyright = "{COPYRIGHT}"'),
        (r'^ProductName = "RustDesk"$', f'ProductName = "{ASCII_NAME}"'),
        (r'^FileDescription = "RustDesk Remote Desktop"$', f'FileDescription = "{ASCII_NAME}"'),
    ])
    print("apply_brand: done")
    return 0


if __name__ == "__main__":
    sys.exit(main())

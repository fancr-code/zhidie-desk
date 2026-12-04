"""Apply the 知迭云电脑 brand to the source tree right before a CI build.

Icons and Windows version-info strings are swapped in here instead of being committed,
so the branch's own diff against upstream stays small and upstream merges stay clean.
Run from the repository root:  python res/zhidie/apply_brand.py [--host] [--mac]

--host builds 知迭云电脑被控端 for the platform's cloud PCs: brand-host.json replaces brand.json
(incoming only, platform binding, its own APP_NAME, install dir and service).
--mac adds macOS bundle branding and keeps its permission help cards visible (requires --host).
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


def apply_mac_brand():
    import json

    brand_path = rel("res/zhidie/brand.json")
    with open(brand_path, encoding="utf-8") as f:
        app_name = json.load(f)["app-name"]

    patch(rel("flutter/macos/Runner/Configs/AppInfo.xcconfig"), [
        (r'^PRODUCT_NAME = RustDesk$', f'PRODUCT_NAME = {app_name}'),
        (r'^PRODUCT_COPYRIGHT = .*$', f'PRODUCT_COPYRIGHT = {COPYRIGHT}'),
    ])

    project_path = rel("flutter/macos/Runner.xcodeproj/project.pbxproj")
    bundle_pattern = r'PRODUCT_BUNDLE_IDENTIFIER = com\.carriez\.rustdesk;'
    with open(project_path, encoding="utf-8") as f:
        if len(re.findall(bundle_pattern, f.read())) != 3:
            raise SystemExit(f"apply_brand: expected 3 bundle identifiers in {project_path}")
    patch(project_path, [
        (bundle_pattern, 'PRODUCT_BUNDLE_IDENTIFIER = top.fancr.zhidiehost;'),
    ])

    patch(rel("flutter/macos/Runner/Info.plist"), [
        (r'(<key>CFBundleURLName</key>\s*<string>)com\.carriez\.rustdesk(</string>)',
         r'\g<1>top.fancr.zhidiehost\g<2>'),
        (r'(<key>CFBundleURLSchemes</key>\s*<array>\s*<string>)rustdesk(</string>)',
         r'\g<1>zhidiehost\g<2>'),
    ])
    patch(rel("build.py"), [
        (r'(?<=Products/Release/)RustDesk\.app(?=/Contents/MacOS/)', f'{app_name}.app'),
    ])
    patch(brand_path, [
        (r'("hide-help-cards"\s*:\s*)"Y"', r'\g<1>"N"'),
    ])


def main() -> int:
    if "--mac" in sys.argv[1:] and not HOST:
        raise SystemExit("apply_brand: --mac requires --host")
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
    if "--mac" in sys.argv[1:]:
        apply_mac_brand()
    print("apply_brand: done")
    return 0


if __name__ == "__main__":
    sys.exit(main())

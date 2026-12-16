"""Apply the 知迭云电脑 brand to the source tree right before a CI build.

Icons and Windows version-info strings are swapped in here instead of being committed,
so the branch's own diff against upstream stays small and upstream merges stay clean.
Run from the repository root:  python res/zhidie/apply_brand.py [--host] [--mac]

--host builds 知迭云电脑被控端 for the platform's cloud PCs: brand-host.json replaces brand.json
(incoming only, platform binding, its own APP_NAME, install dir and service).
--mac brands the macOS client, or the host with --host --mac.
"""
import os
import re
import shutil
import sys

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
ICONS = os.path.join(ROOT, "res", "zhidie", "icons")

HOST = "--host" in sys.argv[1:]
DISPLAY_NAME = "知迭云电脑被控端" if HOST else "知迭云电脑"
# The company name is spelled exactly like the subject of the certificate that signs the
# installers. A file that names one maker and is signed by another looks repackaged, and
# antivirus reputation checks count that against it (Defender flagged 1.5.40 and 1.5.45).
COMPANY = "杭州知迭智能有限公司"
COPYRIGHT = f"Copyright (C) 2026 {COMPANY}"
# What a built file may not say about itself. The licence text, the source headers and the
# About page keep the RustDesk notices; the version details of our own builds do not.
# librustdesk.dll is the library's real file name (the app loads it by that name), so it passes.
UPSTREAM_IDENTITY = re.compile(r"(?<!lib)rustdesk|Purslane", re.I)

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


def brand_app_name():
    import json

    with open(rel("res/zhidie/brand.json"), encoding="utf-8") as f:
        return json.load(f)["app-name"]


def winres_manifests():
    """Every Cargo.toml in the tree that stamps version details into a Windows binary."""
    found = []
    for folder, dirs, files in os.walk(ROOT):
        dirs[:] = [d for d in dirs if d not in {".git", "target", "node_modules", "build", ".dart_tool"}]
        if "Cargo.toml" in files:
            path = os.path.join(folder, "Cargo.toml")
            with open(path, encoding="utf-8") as f:
                if "[package.metadata.winres]" in f.read():
                    found.append(path)
    return sorted(found)


def winres_section(text):
    return text.split("[package.metadata.winres]", 1)[1].split("\n[", 1)[0]


def check_windows_identity(manifests, rc):
    """Fail the build when a Windows binary would still introduce itself as upstream."""
    problems = []
    for path in manifests:
        with open(path, encoding="utf-8") as f:
            section = winres_section(f.read())
        for line in section.splitlines():
            if not line.startswith("#") and UPSTREAM_IDENTITY.search(line):
                problems.append(f"{os.path.relpath(path, ROOT)}: {line.strip()}")
        if f'CompanyName = "{COMPANY}"' not in section:
            problems.append(f"{os.path.relpath(path, ROOT)}: CompanyName is not {COMPANY}")
    with open(rc, encoding="utf-8") as f:
        for line in f:
            if line.lstrip().startswith("VALUE ") and UPSTREAM_IDENTITY.search(line):
                problems.append(f"{os.path.relpath(rc, ROOT)}: {line.strip()}")
    if problems:
        raise SystemExit(
            "apply_brand: these version details still name upstream instead of 知迭.\n  "
            + "\n  ".join(problems)
            + "\nAdd the file to WINRES_NAMES in res/zhidie/apply_brand.py (or extend the Runner.rc"
            " patterns) so the built file carries the company that signs it."
        )


def apply_mac_brand():
    brand_path = rel("res/zhidie/brand.json")
    app_name = brand_app_name()
    scheme = app_name.lower()
    bundle_id = f"top.fancr.{scheme}"

    config = rel("flutter/macos/Runner/Configs/AppInfo.xcconfig")
    if not HOST:
        patch(config, [
            (r'^PRODUCT_BUNDLE_IDENTIFIER = .*$', f'PRODUCT_BUNDLE_IDENTIFIER = {bundle_id}'),
        ])
    patch(config, [
        (r'^PRODUCT_NAME = RustDesk$', f'PRODUCT_NAME = {app_name}'),
        (r'^PRODUCT_COPYRIGHT = .*$', f'PRODUCT_COPYRIGHT = {COPYRIGHT}'),
    ])

    project_path = rel("flutter/macos/Runner.xcodeproj/project.pbxproj")
    bundle_pattern = r'PRODUCT_BUNDLE_IDENTIFIER = com\.carriez\.rustdesk;'
    with open(project_path, encoding="utf-8") as f:
        if len(re.findall(bundle_pattern, f.read())) != 3:
            raise SystemExit(f"apply_brand: expected 3 bundle identifiers in {project_path}")
    patch(project_path, [
        (bundle_pattern, f'PRODUCT_BUNDLE_IDENTIFIER = {bundle_id};'),
    ])

    patch(rel("flutter/macos/Runner/Info.plist"), [
        (r'(<key>CFBundleURLName</key>\s*<string>)com\.carriez\.rustdesk(</string>)',
         rf'\g<1>{bundle_id}\g<2>'),
        (r'(<key>CFBundleURLSchemes</key>\s*<array>\s*<string>)rustdesk(</string>)',
         rf'\g<1>{scheme}\g<2>'),
    ])
    patch(rel("build.py"), [
        (r'(?<=Products/Release/)RustDesk\.app(?=/Contents/MacOS/)', f'{app_name}.app'),
    ])
    if HOST:
        patch(brand_path, [
            (r'("hide-help-cards"\s*:\s*)"Y"', r'\g<1>"N"'),
        ])
    else:
        # Only the Release configuration uses Release.entitlements (Profile shares Debug's).
        patch(project_path, [
            (r'^(\s*)CODE_SIGN_ENTITLEMENTS = Runner/Release\.entitlements;$',
             r'\g<0>\n\1SWIFT_ACTIVE_COMPILATION_CONDITIONS = "$(inherited) ZHIDIE_DESK_RELEASE";'),
        ])


def patch_wss_nodelay():
    """Upstream hbb_common dials wss with Nagle on while its raw TCP path sets TCP_NODELAY, so on
    our wss relay routes a small input packet sent behind video waited for an ACK. The submodule
    tracks upstream, so the line is flipped here instead of in a fork."""
    path = rel("libs/hbb_common/src/websocket.rs")
    old, new = "let disable_nagle = false;", "let disable_nagle = true;"
    with open(path, encoding="utf-8") as f:
        s = f.read()
    if s.count(new) == 1 and old not in s:
        return
    if s.count(old) != 1:
        raise SystemExit(f"apply_brand: {path} no longer has exactly 1 line with {old}; update the patch")
    with open(path, "w", encoding="utf-8", newline="") as f:
        f.write(s.replace(old, new))


def main() -> int:
    if HOST:
        shutil.copyfile(rel("res/zhidie/brand-host.json"), rel("res/zhidie/brand.json"))
    for src, dsts in COPIES.items():
        for dst in dsts:
            shutil.copyfile(os.path.join(ICONS, src), rel(dst))

    app_name = brand_app_name()   # ZhidieDesk or ZhidieHost: CI renames rustdesk.exe to this
    rc = rel("flutter/windows/runner/Runner.rc")
    patch(rc, [
        (r'VALUE "CompanyName", ".*?"', f'VALUE "CompanyName", "{COMPANY}"'),
        (r'VALUE "FileDescription", ".*?"', f'VALUE "FileDescription", "{DISPLAY_NAME}"'),
        (r'VALUE "InternalName", ".*?"', f'VALUE "InternalName", "{app_name}"'),
        (r'VALUE "LegalCopyright", ".*?"', f'VALUE "LegalCopyright", "{COPYRIGHT}"'),
        (r'VALUE "OriginalFilename", ".*?"', f'VALUE "OriginalFilename", "{app_name}.exe"'),
        (r'VALUE "ProductName", ".*?"', f'VALUE "ProductName", "{DISPLAY_NAME}"'),
    ])

    # File name each manifest's binary ships under. libs/portable is the self-extracting
    # installer itself: the file customers download, the one that gets signed and the one
    # Windows names in its "allow this app" prompt.
    WINRES_NAMES = {
        rel("Cargo.toml"): "librustdesk.dll",
        rel("libs/portable/Cargo.toml"): f"{app_name}.exe",
    }
    for path, original in WINRES_NAMES.items():
        patch(path, [
            (r'^LegalCopyright = ".*"$', f'CompanyName = "{COMPANY}"\nLegalCopyright = "{COPYRIGHT}"'),
            (r'^ProductName = "RustDesk"$', f'ProductName = "{DISPLAY_NAME}"'),
            (r'^FileDescription = "RustDesk Remote Desktop"$', f'FileDescription = "{DISPLAY_NAME}"'),
            (r'^OriginalFilename = "rustdesk\.exe"$', f'OriginalFilename = "{original}"'),
        ])
    check_windows_identity(winres_manifests(), rc)
    patch_wss_nodelay()
    if "--mac" in sys.argv[1:]:
        apply_mac_brand()
    print("apply_brand: done")
    return 0


if __name__ == "__main__":
    sys.exit(main())

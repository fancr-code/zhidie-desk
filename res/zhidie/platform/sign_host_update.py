#!/usr/bin/env python3
"""Sign a ZhidieHost update locally; upload only the installer and signed JSON."""
import argparse
import base64
import hashlib
import json
import os
import re
import sys
import tempfile
from pathlib import Path

from sign_client_manifest import DEFAULT_KEY, pinned_public_key, valid_url

try:
    from cryptography.hazmat.primitives import serialization
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
except ImportError:
    Ed25519PrivateKey = None

MAX_SIZE = 400 * 1024 ** 2


def sign_host_update(exe, build, url=None, key=DEFAULT_KEY, out="host-signed.json", *, version, arch="x64"):
    if Ed25519PrivateKey is None:
        raise ValueError("缺少 cryptography；请在本机运行 python -m pip install cryptography 后重试")
    if type(build) is not int or not 0 < build <= 2 ** 63 - 1:
        raise ValueError("build 必须为正整数，最大 2^63-1")
    if not isinstance(version, str) or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}", version):
        raise ValueError("version 必须是有效的版本号")
    if arch not in ("x64", "arm64"):
        raise ValueError("arch 必须为 x64 或 arm64")
    suffix = "-arm64" if arch == "arm64" else ""
    url = f"https://relay-sg.fancr.top/zhidie/dl/ZhidieHost-{build}{suffix}.exe" if url is None else url
    if not valid_url(url):
        raise ValueError("url 必须为 fancr.top 或其子域的 HTTPS，无用户信息、端口、查询或片段")
    exe, key, out = Path(exe), Path(key), Path(out)
    if exe.suffix.lower() != ".exe":
        raise ValueError("请指定 Windows exe 安装包")
    if out.resolve() in (key.resolve(), exe.resolve()):
        raise ValueError("输出路径不能覆盖私钥或安装包")
    pinned = pinned_public_key()
    pem = key.read_bytes()
    if not pem.startswith(b"-----BEGIN PRIVATE KEY-----"):
        raise ValueError("私钥必须为未加密的 PKCS8 PEM Ed25519 私钥")
    try:
        private = serialization.load_pem_private_key(pem, password=None)
    except (ValueError, TypeError):
        raise ValueError("无法加载未加密的 PKCS8 PEM Ed25519 私钥") from None
    if not isinstance(private, Ed25519PrivateKey):
        raise ValueError("私钥必须为 Ed25519")
    public = base64.b64encode(private.public_key().public_bytes(
        serialization.Encoding.Raw, serialization.PublicFormat.Raw)).decode("ascii")
    if public != pinned:
        raise ValueError("公钥与 Rust CLIENT_PUBKEY 不匹配，拒绝签名")
    digest, size = hashlib.sha256(), 0
    with exe.open("rb") as source:
        while chunk := source.read(64 * 1024):
            size += len(chunk)
            if size > MAX_SIZE:
                raise ValueError("安装包最大 400 MiB")
            digest.update(chunk)
    if not size:
        raise ValueError("安装包不能为空")
    fields = {"kind": "host", "build": build, "version": version, "url": url, "size": size, "sha256": digest.hexdigest()}
    if arch == "arm64":
        fields["arch"] = arch
    data = json.dumps(fields, ensure_ascii=False, separators=(",", ":"))
    envelope = {"data": data, "sig": base64.b64encode(private.sign(data.encode("utf-8"))).decode("ascii")}
    encoded = json.dumps(envelope, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    if len(encoded) > 64 * 1024:
        raise ValueError("更新清单最大 64 KiB")
    temporary = None
    try:
        with tempfile.NamedTemporaryFile(dir=out.parent, delete=False) as dest:
            temporary = Path(dest.name)
            dest.write(encoded)
            dest.flush()
            os.fsync(dest.fileno())
        os.replace(temporary, out)
        temporary = None
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)
    return envelope


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe")
    parser.add_argument("--build", type=int, required=True)
    parser.add_argument("--version", required=True, help="安装包版本号，供被控端手动检查更新显示")
    parser.add_argument("--arch", choices=("x64", "arm64"), default="x64")
    parser.add_argument("--url")
    parser.add_argument("--key", type=Path, default=DEFAULT_KEY)
    parser.add_argument("--out", type=Path, default=Path("host-signed.json"))
    args = parser.parse_args()
    try:
        sign_host_update(args.exe, args.build, args.url, args.key, args.out, version=args.version, arch=args.arch)
    except (OSError, ValueError, TypeError) as error:
        print(f"签名失败：{error}", file=sys.stderr)
        raise SystemExit(1) from None
    print(f"已写入被控端签名清单：{args.out}")


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Sign a ZhidieDesk release locally. The private key never leaves this machine."""
import argparse
import base64
import hashlib
import json
import os
import re
import sys
import tempfile
import time
from pathlib import Path
from urllib.parse import urlsplit

try:
    from cryptography.hazmat.primitives import serialization
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
except ImportError:
    Ed25519PrivateKey = None

DEFAULT_KEY = Path("E:/claude/知迭密钥/client-sign-private.pem")
RUST_UPDATE_FILE = Path(__file__).resolve().parents[3] / "src" / "zhidie_update.rs"
MAX_SIZE = 2 * 1024 ** 3


def pinned_public_key():
    source = RUST_UPDATE_FILE.read_text(encoding="utf-8")
    match = re.search(r'^\s*(?:pub\(super\)\s+)?const CLIENT_PUBKEY:\s*&str\s*=\s*"([^"]*)";', source, re.MULTILINE)
    if not match:
        raise ValueError("无法从 src/zhidie_update.rs 读取 CLIENT_PUBKEY 常量")
    encoded = match.group(1)
    if len(base64.b64decode(encoded, validate=True)) != 32:
        raise ValueError("Rust 固定公钥必须为 32 字节的 base64")
    return encoded


def valid_url(value):
    try:
        parsed = urlsplit(value)
        host = parsed.hostname or ""
        return (value.startswith("https://") and bool(host)
                and (host == "fancr.top" or host.endswith(".fancr.top"))
                and parsed.netloc.lower() == host and parsed.port is None
                and parsed.username is None and parsed.password is None
                and not any(c in value for c in "?#\\")
                and all(32 < ord(c) < 127 for c in value))
    except ValueError:
        return False


def sign_manifest(exe, version, build, notes="", url=None, key=DEFAULT_KEY, out="latest.json"):
    if Ed25519PrivateKey is None:
        raise ValueError("缺少 cryptography；请在本机运行 python -m pip install cryptography 后重试")
    if not isinstance(version, str) or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}", version):
        raise ValueError("version 必须为 1–64 位安全版本号")
    if type(build) is not int or not 0 < build <= 2 ** 63 - 1:
        raise ValueError("build 必须为正整数，最大 2^63-1")
    if not isinstance(notes, str) or len(notes) > 8192:
        raise ValueError("notes 最多 8192 字符")
    download_url = url if url is not None else f"https://dl.fancr.top/zhidie/ZhidieDesk-{version}.exe"
    if not valid_url(download_url):
        raise ValueError("url 必须为 fancr.top 或其子域的 HTTPS 地址，且不含用户信息、端口、查询串或片段")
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
        raise ValueError(f"公钥不匹配，拒绝写入清单。\nRust 固定公钥：{pinned}\n此私钥的公钥：{public}")
    digest, size = hashlib.sha256(), 0
    with exe.open("rb") as source:
        while chunk := source.read(64 * 1024):
            size += len(chunk)
            if size > MAX_SIZE:
                raise ValueError("安装包最大 2 GiB")
            digest.update(chunk)
    if not size:
        raise ValueError("安装包不能为空")
    data = json.dumps({"build": build, "version": version, "sha256": digest.hexdigest(), "size": size,
                       "url": download_url, "notes": notes, "published": int(time.time())},
                      ensure_ascii=False, separators=(",", ":"))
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
    parser.add_argument("--version", required=True)
    parser.add_argument("--build", type=int, required=True)
    notes = parser.add_mutually_exclusive_group()
    notes.add_argument("--notes", default="")
    notes.add_argument("--notes-file", type=Path)
    parser.add_argument("--url")
    parser.add_argument("--key", type=Path, default=DEFAULT_KEY)
    parser.add_argument("--out", type=Path, default=Path("latest.json"))
    args = parser.parse_args()
    try:
        text = args.notes
        if args.notes_file is not None:
            with args.notes_file.open(encoding="utf-8") as source:
                text = source.read(8193)
        sign_manifest(args.exe, args.version, args.build, text, args.url, args.key, args.out)
    except (OSError, ValueError, TypeError) as error:
        print(f"签名失败：{error}", file=sys.stderr)
        raise SystemExit(1) from None
    print(f"已写入签名清单：{args.out}")


if __name__ == "__main__":
    main()

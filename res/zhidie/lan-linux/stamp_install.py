"""Usage: python3 stamp_install.py v1.98.10 <directory with both tarballs>."""

import argparse
import hashlib
import re
from pathlib import Path


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as archive:
        for chunk in iter(lambda: archive.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("version")
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", args.version):
        parser.error("version must be vMAJOR.MINOR.PATCH")

    script = Path(__file__).with_name("install.sh").read_text(encoding="utf-8")
    values = {"@VERSION@": args.version}
    for arch in ("amd64", "arm64"):
        archive = args.directory / f"zhidie-lan-{args.version}-linux-{arch}.tar.gz"
        values[f"@SHA256_{arch.upper()}@"] = sha256(archive)
    for placeholder, value in values.items():
        if script.count(placeholder) != 1:
            parser.error(f"expected one {placeholder} in the install script")
        script = script.replace(placeholder, value)
    (args.directory / "install.sh").write_bytes(script.encode("utf-8"))


if __name__ == "__main__":
    main()

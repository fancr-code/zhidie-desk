#!/usr/bin/env python3
"""Read an ARM64 CI installer without running it. Write files/ and manifest.json."""

import argparse
import hashlib
import json
import re
import stat
import struct
import sys
import unicodedata
from pathlib import Path

import brotli


MAGIC = b"rustdesk"
MAX_INSTALLER = 256 << 20
MAX_FILE = 128 << 20
MAX_TOTAL = 512 << 20
MAX_FILES = 4096
MAX_PATH = 1024


def span(data, offset, size):
    if offset < 0 or size < 0 or size > len(data) - offset:
        raise ValueError("offset or length outside container")
    return data[offset:offset + size]


def fields(data, offset, fmt):
    return struct.unpack(fmt, span(data, offset, struct.calcsize(fmt)))


def unique(pattern, data):
    matches = re.finditer(pattern, data)
    match = next(matches, None)
    if match is None or next(matches, None) is not None:
        raise ValueError("missing or ambiguous data.bin or app_metadata.toml")
    return match


def pe_payloads(image):
    pe, = fields(image, 0x3c, "<I")
    if image[:2] != b"MZ" or pe < 64 or span(image, pe, 4) != b"PE\0\0":
        raise ValueError("invalid PE header")
    machine, count, size = fields(image, pe + 4, "<HH12xH")
    optional = span(image, pe + 24, size)
    if machine != 0xaa64 or not 1 <= count <= 96 or optional[:2] != b"\x0b\x02":
        raise ValueError("expected an ARM64 PE32+ installer")
    directories, = fields(optional, 108, "<I")
    if not 3 <= directories <= (size - 112) // 8:
        raise ValueError("invalid PE directory count")
    resource_rva, resource_size = fields(optional, 128, "<II")
    table = pe + 24 + size
    sections = {}
    ranges = [(0, table + count * 40)]
    mapped = []
    for index in range(count):
        name, virtual, rva, raw, pos = fields(image, table + index * 40, "<8sIIII16x")
        name = name.rstrip(b"\0")
        if rva + virtual > 1 << 32 or any(rva < end and rva + virtual > start for start, end in mapped):
            raise ValueError("invalid PE virtual address range")
        mapped.append((rva, rva + virtual))
        if not raw:
            continue
        if name in sections or any(pos < end and pos + raw > start for start, end in ranges):
            raise ValueError("duplicate or overlapping PE section")
        ranges.append((pos, pos + raw))
        sections[name] = (rva, span(image, pos, raw)[:virtual])
    if b".rdata" not in sections or b".rsrc" not in sections:
        raise ValueError("missing installer sections")
    base, resources = sections[b".rsrc"]
    resources = span(resources, resource_rva - base, resource_size)
    package = read_package(resources, resource_rva)

    # Both include_bytes! constants live in .rdata. Other occurrences of "rustdesk"
    # (the suffix of librustdesk.dll, for example) have no big-endian path length.
    data = sections[b".rdata"][1]
    start = unique(MAGIC + b"\0\0", data).start()
    timestamp = unique(rb"timestamp = ([1-9][0-9]{12})\r?\n", data)
    return data[start:], package, int(timestamp[1])


def read_package(resources, base):
    """Follow the PE resource tree by type, name and language, as in bin_reader.rs."""
    remaining = MAX_FILES

    def entries(offset):
        nonlocal remaining
        named, ids = fields(resources, offset + 12, "<HH")
        remaining -= named + ids
        if remaining < 0:
            raise ValueError("too many resource entries")
        table = span(resources, offset + 16, 8 * (named + ids))
        seen = set()
        for index, (key, value) in enumerate(struct.iter_unpack("<II", table)):
            if (index < named) != bool(key & 0x80000000):
                raise ValueError("invalid resource name count")
            if key & 0x80000000:
                at = key & 0x7fffffff
                length, = fields(resources, at, "<H")
                if not 1 <= length <= MAX_PATH:
                    raise ValueError("invalid resource name length")
                key = bytes(span(resources, at + 2, 2 * length)).decode("utf-16le").upper()
            if key in seen:
                raise ValueError("duplicate resource key")
            seen.add(key)
            yield key, value

    def directory(value):
        if not value & 0x80000000:
            raise ValueError("expected a resource directory")
        return entries(value & 0x7fffffff)

    package = None
    for kind, names in entries(0):
        for name, languages in directory(names):
            is_package = kind == 10 and name == "RDPKG"  # RT_RCDATA
            for _, entry in directory(languages):
                if entry & 0x80000000:
                    raise ValueError("expected a resource data entry")
                rva, size = fields(resources, entry, "<II8x")
                data = span(resources, rva - base, size)
                if is_package:
                    if package is not None:
                        raise ValueError("ambiguous RDPKG resource")
                    package = data
            if is_package and package is None:
                raise ValueError("empty RDPKG directory")
    return package


def relative(raw):
    if not 1 <= len(raw) <= MAX_PATH:
        raise ValueError("invalid path length")
    name = bytes(raw).decode("utf-8").replace("\\", "/").removeprefix("./")
    parts = name.split("/")
    if len(parts) > 64 or not name.isprintable() or re.search(r'[:<>"|?*]', name):
        raise ValueError(f"invalid path {name!r}")
    for part in parts:
        device = part.split(".")[0].rstrip().upper()
        if (not part or part.endswith((" ", ".")) or len(part) > 255
                or re.fullmatch(r"CON|PRN|AUX|NUL|CONIN\$|CONOUT\$|(?:COM|LPT)[0-9¹²³]", device)):
            raise ValueError(f"unsafe path {name!r}")
    return name


def parse_blob(data, embedded):
    if data[:8] != MAGIC:
        raise ValueError("bad payload magic")
    pos = len(MAGIC)
    files = []
    while data[pos:pos + 8] != MAGIC:
        if len(files) >= MAX_FILES:
            raise ValueError("too many files")
        length, = fields(data, pos, ">I")
        path = relative(span(data, pos + 4, length))
        pos += 4 + length
        size, = fields(data, pos, ">I")
        compressed = span(data, pos + 4, size)
        pos += 4 + size
        digest = bytes(span(data, pos, 32))
        if not size or not re.fullmatch(b"[0-9a-f]{32}", digest):
            raise ValueError(f"invalid record for {path}")
        files.append((path, compressed, digest))
        pos += 32
    pos += len(MAGIC)
    if embedded:
        # generate.py writes no length for the final exe. In the CI shell the
        # next literal is read_embedded()'s error string, not part of the path.
        boundary = b"bin file is not valid!"
        tail = bytes(data[pos:pos + MAX_PATH + len(boundary)])
        raw_exe, found, _ = tail.partition(boundary)
        if not found:
            raise ValueError("cannot delimit embedded executable")
        exe = relative(raw_exe)
    else:
        exe = relative(data[pos:])
    if not exe.lower().endswith(".exe"):
        raise ValueError("invalid main executable")
    return files, exe


def records(image):
    embedded, package, timestamp = pe_payloads(image)
    files, exe = parse_blob(embedded, True)
    package_paths = []
    if package is not None:
        extra, package_exe = parse_blob(package, False)
        package_paths = [name for name, _, _ in extra]
        if package_exe != exe:
            files = [(package_exe if name == exe else name, raw, md5) for name, raw, md5 in files]
            exe = package_exe
        files.extend(extra)
    if len(files) > MAX_FILES or not any(name == exe for name, _, _ in files):
        raise ValueError("too many files or missing main executable")
    keys = {unicodedata.normalize("NFC", name).casefold() for name, _, _ in files}
    if len(keys) != len(files):
        raise ValueError("duplicate path")
    for key in keys:
        while "/" in key:
            key = key.rsplit("/", 1)[0]
            if key in keys:
                raise ValueError("file used as a directory")
    return sorted(files), exe, package_paths, timestamp


def check_directory(path):
    info = path.lstat()
    if not stat.S_ISDIR(info.st_mode) or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
        raise ValueError(f"unsafe directory {path}")


def write_file(path, raw, expected, limit):
    decoder = brotli.Decompressor()
    size = 0
    md5, sha = hashlib.md5(), hashlib.sha256()
    with path.open("xb") as out:
        while not decoder.is_finished():
            chunk = decoder.process(raw, output_buffer_limit=1 << 20)
            raw = b""
            if not chunk and not decoder.is_finished():
                raise ValueError(f"truncated Brotli stream for {path}")
            size += len(chunk)
            if size > limit:
                raise ValueError(f"decompressed size exceeds limit for {path}")
            md5.update(chunk)
            sha.update(chunk)
            out.write(chunk)
    if md5.hexdigest().encode() != expected:
        raise ValueError(f"MD5 mismatch for {path}")
    return size, sha.hexdigest()


def unpack(installer, output):
    output = Path(output).absolute()
    if ".." in output.parts:
        raise ValueError("output path must be normalized")
    for parent in reversed(output.parents):
        check_directory(parent)
    output.mkdir(exist_ok=True)
    check_directory(output)
    if any(output.iterdir()):
        raise ValueError("output directory must be empty")
    with Path(installer).open("rb") as source:
        length = source.seek(0, 2)
        if length > MAX_INSTALLER:
            raise ValueError("installer too large")
        source.seek(0)
        image = source.read(length + 1)
    if len(image) != length:
        raise ValueError("installer changed during read")
    files, exe, package_paths, timestamp = records(memoryview(image))
    root = output / "files"
    root.mkdir()
    entries = []
    remaining = MAX_TOTAL
    for name, raw, digest in files:
        directory = root
        check_directory(directory)
        *parents, leaf = name.split("/")
        for part in parents:
            directory /= part
            directory.mkdir(exist_ok=True)
            check_directory(directory)
        size, sha = write_file(directory / leaf, raw, digest, min(MAX_FILE, remaining))
        remaining -= size
        entries.append(dict(path=name, size=size, sha256=sha))
    manifest = dict(main_exe=exe, package_paths=package_paths, timestamp=timestamp, files=entries)
    with (output / "manifest.json").open("x", encoding="utf-8") as out:
        json.dump(manifest, out, indent=2)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("installer", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    try:
        unpack(args.installer, args.output)
    except (OSError, ValueError, brotli.error) as error:
        sys.exit(f"Cannot unpack installer: {error}")

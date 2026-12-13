import hashlib
import json
import os
import struct
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import brotli

from res.zhidie import unpack_installer as reader


EXE = b".\\ZhidieHost.exe"
PE = 128
TABLE = PE + 24 + 240


def blob(files, exe=EXE):
    result = bytearray(b"rustdesk")
    for name, data in files:
        for field in name, brotli.compress(data, quality=1):
            result.extend(struct.pack(">I", len(field)) + field)
        result.extend(hashlib.md5(data).hexdigest().encode())
    return result + b"rustdesk" + exe


def installer(payload, package=None):
    # Minimal PE32+ with the two include_bytes! constants and optional RT_RCDATA.
    data = payload + b"bin file is not valid!timestamp = 1797019003829\r\n"
    resources = bytearray(16)
    if package is not None:
        resources = bytearray(100) + package
        struct.pack_into("<HHII", resources, 12, 0, 1, 10, 0x80000018)
        struct.pack_into("<HHII", resources, 36, 1, 0, 0x80000058, 0x80000030)
        struct.pack_into("<HHII", resources, 60, 0, 1, 1033, 72)
        struct.pack_into("<II", resources, 72, 0x2064, len(package))
        struct.pack_into("<H10s", resources, 88, 5, "RDPKG".encode("utf-16le"))
    image = bytearray(512)
    image[:2] = b"MZ"
    struct.pack_into("<I", image, 60, PE)
    struct.pack_into("<4sHH12xH2xH", image, PE, b"PE\0\0", 0xaa64, 2, 240, 0x20b)
    struct.pack_into("<I16xII", image, PE + 24 + 108, 16, 0x2000, len(resources))
    for i, (name, section) in enumerate(((b".rdata", data), (b".rsrc", resources))):
        struct.pack_into("<8sIIII", image, TABLE + i * 40, name, len(section),
                         (i + 1) * 4096, len(section), len(image))
        image.extend(section)
    return image


class UnpackTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.base = Path(temp.name)
        self.source = self.base / "ci.exe"
        self.output = self.base / "out"
        self.files = [(EXE, b"main"), (b".\\data\\test.txt", b"contents")]

    def reject(self, image, reason=""):
        self.source.write_bytes(image)
        with self.assertRaisesRegex(ValueError, reason):
            reader.unpack(self.source, self.output)
        self.assertFalse((self.output / "manifest.json").exists())
        self.assertEqual(set(self.base.iterdir()), {self.source, self.output})

    def test_round_trip(self):
        package = blob([(b".\\extra.txt", b"extra")])
        self.source.write_bytes(installer(blob(self.files), package))
        reader.unpack(self.source, self.output)
        manifest = json.loads((self.output / "manifest.json").read_text())
        self.assertEqual(manifest["main_exe"], "ZhidieHost.exe")
        self.assertEqual(manifest["package_paths"], ["extra.txt"])
        self.assertEqual(manifest["timestamp"], 1797019003829)
        expected = {"ZhidieHost.exe": b"main", "data/test.txt": b"contents", "extra.txt": b"extra"}
        self.assertEqual(len(manifest["files"]), len(expected))
        for item in manifest["files"]:
            name = item["path"]
            data = (self.output / "files" / name).read_bytes()
            self.assertEqual(data, expected[name])
            self.assertEqual(item["size"], len(data))
            self.assertEqual(item["sha256"], hashlib.sha256(data).hexdigest())

    def test_bad_lengths_offsets_counts_and_magic(self):
        payload = blob(self.files)
        self.reject(installer(payload)[:-1])
        self.reject(installer(payload[:-1]))
        self.reject(installer(payload[1:]))
        self.reject(installer(payload + b"\0extra"), "invalid path")
        for offset in (8, 12 + len(EXE)):
            damaged = payload.copy()
            struct.pack_into(">I", damaged, offset, 0xffffffff)
            self.reject(installer(damaged))
        for offset in (60, PE + 6, TABLE + 20, PE + 24 + 128):
            image = installer(payload)
            struct.pack_into("<I", image, offset, 0xffffffff)
            self.reject(image)
        package = blob([(b"./extra.txt", b"extra")])
        image = installer(payload, package)
        struct.pack_into("<I", image, len(image) - len(package) - 100 + 72, 0xffffffff)
        self.reject(image)
        self.reject(installer(payload).replace(b"timestamp =", b"timestamp ?"))

    def test_bad_checksum(self):
        payload = blob(self.files)
        self.reject(installer(payload.replace(hashlib.md5(b"main").hexdigest().encode(), b"0" * 32)),
                    "MD5 mismatch")

    def test_decompression_limits(self):
        image = installer(blob([(EXE, b"A" * (4 << 20))]))
        with patch.object(reader, "MAX_FILE", 3 << 20):
            self.reject(image, "decompressed size")
        with tempfile.TemporaryDirectory(dir=self.output) as subdir:
            self.source.write_bytes(installer(blob(self.files)))
            with patch.object(reader, "MAX_TOTAL", 8), self.assertRaisesRegex(ValueError, "decompressed size"):
                reader.unpack(self.source, subdir)

    def test_invalid_and_duplicate_paths(self):
        for name in (b"/escape", b"\\escape", b"\\\\server\\share", b"C:\\escape", b"C:escape",
                     b"../../escape", b"data\\..\\escape", b"file:stream", b".\\NUL.txt",
                     b"file.", b"a//b", b"data/TEST.txt", b"./ZhidieHost.exe", b"data"):
            with self.subTest(name=name):
                self.reject(installer(blob(self.files + [(name, b"x")])), "path|file used as a directory")
        self.reject(installer(blob(self.files, exe=b"..\\escape.exe")))

    def test_output_with_link(self):
        self.source.write_bytes(installer(blob(self.files)))
        self.output.mkdir()
        outside = self.base / "keep"
        outside.write_bytes(b"unchanged")
        os.link(outside, self.output / "manifest.json")
        with self.assertRaises(ValueError):
            reader.unpack(self.source, self.output)
        self.assertEqual(outside.read_bytes(), b"unchanged")
        self.assertFalse((self.output / "files").exists())

    def test_linked_output_or_parent(self):
        self.source.write_bytes(installer(blob(self.files)))
        outside = self.base / "outside"
        outside.mkdir()
        try:
            self.output.symlink_to(outside, target_is_directory=True)
        except OSError as error:
            if getattr(error, "winerror", None) != 1314:
                raise
            import _winapi
            _winapi.CreateJunction(str(outside), str(self.output))
        for path in (self.output, self.output / "child"):
            with self.assertRaises(ValueError):
                reader.unpack(self.source, path)
        self.assertEqual(list(outside.iterdir()), [])


if __name__ == "__main__":
    unittest.main()

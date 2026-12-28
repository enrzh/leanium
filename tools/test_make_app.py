"""Check the bundle manifest and macOS icon without running a compiler."""
import math
import re
import runpy
import struct
import subprocess
import tempfile
import unittest
import zlib
from pathlib import Path


class Bundle(unittest.TestCase):
    def test_translation_helper_is_in_the_signed_programs(self):
        tools = Path(__file__).resolve().parent
        package = runpy.run_path(str(tools / "make-app"))
        signature = (tools.parent / "crates/lean_update/src/signature.rs").read_text()
        required = set(re.findall(r'"((?:Helpers|MacOS)/leanium-[a-z]+)"', signature))
        programs = package["PROGRAMS"]
        places = {package["APART"].get(name, "MacOS") + "/" + name for name in programs}
        self.assertEqual(places, required)
        self.assertIn("leanium-translate", programs[1:])
        self.assertNotIn("leanium-translate", package["BINARIES"])
        self.assertTrue((tools / "translate.swift").is_file())


class AppIcon(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        package = runpy.run_path(str(Path(__file__).with_name("make-app")))
        directory = tempfile.TemporaryDirectory(dir=".")
        cls.addClassCleanup(directory.cleanup)
        cls.work = Path(directory.name)
        cls.icns = cls.work / "Leanium.icns"
        package["make_icns"](cls.work, cls.icns)
        cls.source = cls.work / "Leanium.iconset"
        cls.sizes = {
            f"icon_{points}x{points}{suffix}.png": points * scale
            for points in (16, 32, 128, 256, 512)
            for suffix, scale in (("", 1), ("@2x", 2))
        }

    def check_sizes(self, folder):
        self.assertEqual({p.name for p in folder.glob("*.png")}, set(self.sizes))
        for name, size in self.sizes.items():
            with (folder / name).open("rb") as png:
                header = png.read(24)
            self.assertEqual(header[:8], b"\x89PNG\r\n\x1a\n")
            self.assertEqual(struct.unpack(">II", header[16:24]), (size, size), name)

    def test_iconutil_round_trip(self):
        self.assertEqual(self.icns.read_bytes()[:4], b"icns")
        restored = self.work / "restored.iconset"
        subprocess.run(["iconutil", "-c", "iconset", "-o", restored, self.icns], check=True)
        self.check_sizes(restored)

    def test_artwork(self):
        self.check_sizes(self.source)
        for name, size in self.sizes.items():
            with self.subTest(name=name):
                # make-app writes one IDAT with unfiltered RGBA rows.
                png = (self.source / name).read_bytes()
                self.assertEqual(png[24:29], bytes((8, 6, 0, 0, 0)))
                self.assertEqual(png[37:41], b"IDAT")
                rows = zlib.decompress(png[41:-16])
                stride = 1 + 4 * size
                self.assertEqual(len(rows), stride * size)
                self.assertEqual(rows[::stride], bytes(size))
                self.check_pixels(rows, stride, size)

    def check_pixels(self, rows, stride, size):
        background = bytes.fromhex("16181c")
        stem = bytes.fromhex("c9ced6ff")
        foot = bytes.fromhex("4ea1ffff")
        # Distance in pixels beyond the centres of the original rounded corners.
        offsets = [max(0, abs(i + 0.5 - size / 2) - 0.221 * size) for i in range(size)]
        for y, dy in enumerate(offsets):
            for x, dx in enumerate(offsets):
                if 256 <= x * 1024 // size < 448 and 128 <= y * 1024 // size < 704:
                    expected = stem
                elif 256 <= x * 1024 // size < 832 and 704 <= y * 1024 // size < 896:
                    expected = foot
                else:
                    coverage = 0.181 * size + 0.5 - math.hypot(dx, dy)
                    alpha = int(255 * min(1, max(0, coverage)) + 0.5)
                    expected = background + bytes([alpha]) if coverage > 0 else bytes(4)
                start = y * stride + 1 + 4 * x
                actual = rows[start:start + 4]
                if actual != expected:
                    self.fail(f"({x}, {y}) expected #{expected.hex()}, got #{actual.hex()}")


if __name__ == "__main__":
    unittest.main()

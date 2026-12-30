"""Check the bundle manifest and macOS icon without running a compiler."""
import io
import math
import os
import plistlib
import sys
from unittest import mock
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


class Signing(unittest.TestCase):
    identity = "AB" * 20
    team = "AB12345678"
    signed = ["--developer-id", identity, "--team", team]

    def setUp(self):
        self.package = runpy.run_path(str(Path(__file__).with_name("make-app")))
        tmp = tempfile.TemporaryDirectory(dir=".")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        for name in self.package["BINARIES"]:
            (self.root / name).write_bytes(b"fixture")
        self.old = self.root / "Leanium.app/Contents"
        self.old.mkdir(parents=True)
        (self.old / "Info.plist").write_bytes(plistlib.dumps(self.package["info"]("0")))
        (self.old / "marker").touch()
        self.calls = []
        self.rights = {}

    def package_with(self, args, fail=None):
        def simulate(cmd, *, check):
            self.assertTrue(check)
            if Path(cmd[0]).name == "swiftc" or "swiftc" in cmd:
                Path(cmd[cmd.index("-o") + 1]).touch()
            elif Path(cmd[0]).name == "codesign":
                self.assertTrue((self.old / "marker").exists())
                self.calls.append(cmd)
                if "--entitlements" in cmd:
                    path = Path(cmd[cmd.index("--entitlements") + 1])
                    self.rights[Path(cmd[-1]).name] = plistlib.loads(path.read_bytes())
                if fail in cmd:
                    raise subprocess.CalledProcessError(1, cmd)
            else:
                self.fail("unexpected tool")
        main = self.package["main"]
        argv = ["make-app", str(self.root), "--bin", str(self.root), *args]
        with mock.patch.object(sys, "argv", argv), mock.patch.object(subprocess, "run", simulate), \
                mock.patch.dict(main.__globals__, make_icns=lambda *_: None), \
                mock.patch.dict(os.environ, {"LEANIUM_UPDATE_TEAM": self.team}):
            main()

    def test_local_developer_id(self):
        self.package_with(self.signed)
        signs = [c for c in self.calls if "--sign" in c]
        checks = [c for c in self.calls if "--verify" in c]
        helpers = self.package["PROGRAMS"][1:]
        self.assertEqual([Path(c[-1]).name for c in signs], helpers + ["Leanium.app"])
        for c in signs:
            self.assertEqual(c[c.index("--sign") + 1], self.identity)
            self.assertIn("runtime", c)
            self.assertIn("--timestamp=none", c)
            self.assertNotIn("--deep", c)
            self.assertIn("designated =>", " ".join(c))
        jit = {"com.apple.security.cs.allow-jit": True}
        self.assertEqual(self.rights, {"leanium-page": jit, "Leanium.app": jit})
        self.assertEqual({Path(c[-1]).name for c in checks}, set(self.package["PROGRAMS"] + ["Leanium.app"]))
        for c in checks:
            self.assertIn("--strict", c)
            req = next(a for a in c if a.startswith("-R="))
            for part in ["anchor apple generic", "100.6.2.6", "100.6.1.13", self.team, "de.aiity.leanium"]:
                self.assertIn(part, req)
        self.assertIn("--deep", self.calls[-1])
        self.assertFalse((self.old / "marker").exists())

    def test_signing_and_verification_fail_closed(self):
        for fail in ["--sign", "--verify", "--deep"]:
            with self.assertRaises(subprocess.CalledProcessError):
                self.package_with(self.signed, fail)
            self.assertTrue((self.old / "marker").exists())
            self.assertTrue(all("-" not in cmd for cmd in self.calls))

    def test_reject_incomplete_or_unsafe_signing_options(self):
        for args in [self.signed[:2], self.signed[2:], ["--developer-id", "-", "--team", self.team],
                     self.signed[:-1] + ["bad"], self.signed[:-1] + ["XX12345678"],
                     self.signed + ["--entitlements", "unexpected"]]:
            with mock.patch.object(sys, "stderr", io.StringIO()), self.assertRaises(SystemExit) as error:
                self.package_with(args)
            self.assertNotEqual(error.exception.code, 0)
            self.assertFalse(self.calls)

    def test_failed_publish_restores_previous_app(self):
        rename = Path.rename
        def fail_publish(source, dest):
            if dest == self.old.parent and not (source / "Contents/marker").exists():
                raise OSError("simulated rename failure")
            return rename(source, dest)

        with mock.patch.object(Path, "rename", fail_publish), self.assertRaises(OSError):
            self.package_with(self.signed)
        self.assertTrue((self.old / "marker").exists())

    def test_default_is_still_ad_hoc(self):
        self.package_with([])
        signs = [c for c in self.calls if "--sign" in c]
        self.assertEqual(len(signs), len(self.package["PROGRAMS"]))
        self.assertTrue(all(c[c.index("--sign") + 1] == "-" for c in signs))
        self.assertFalse(self.rights)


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

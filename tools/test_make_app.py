"""Check the bundle manifest against the updater without running a compiler."""
import re
import runpy
import unittest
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


if __name__ == "__main__":
    unittest.main()

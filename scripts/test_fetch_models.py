#!/usr/bin/env python3
"""Checks that fetch-models.sh is syntactically valid and verifies only defined directories."""

import re
import subprocess
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("fetch-models.sh")


class FetchModelsScriptTest(unittest.TestCase):
    def test_shell_syntax_is_valid(self) -> None:
        subprocess.run(["bash", "-n", str(SCRIPT)], check=True)

    def test_verification_loop_only_references_defined_directories(self) -> None:
        text = SCRIPT.read_text(encoding="utf-8")
        loop = re.search(r"for dir in \\\n(.*?); do", text, re.DOTALL)
        self.assertIsNotNone(loop, "verification loop not found")
        assert loop is not None
        referenced = re.findall(r'"\$([A-Z][A-Z0-9_]*)"', loop.group(1))
        self.assertTrue(referenced, "verification loop has no directories")
        defined = set(re.findall(r"^([A-Z][A-Z0-9_]*)=", text, re.MULTILINE))
        self.assertEqual(sorted(set(referenced) - defined), [])


if __name__ == "__main__":
    unittest.main()

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("validate_changesets.py")
KNOPE_TOML = """
[packages.sap-server]
versioned_files = ["package.json"]

[packages."@sam-audio/client-sdk"]
versioned_files = ["packages/sap-client-sdk/package.json"]
"""


class ValidateChangesetsTest(unittest.TestCase):
    def run_script(self, changesets: dict[str, str]) -> subprocess.CompletedProcess[str]:
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            (root / "knope.toml").write_text(KNOPE_TOML, encoding="utf-8")
            changeset_dir = root / ".changeset"
            changeset_dir.mkdir()
            for name, content in changesets.items():
                (changeset_dir / name).write_text(content, encoding="utf-8")
            return subprocess.run(
                [sys.executable, str(SCRIPT), str(root)],
                capture_output=True,
                text=True,
                check=False,
            )

    def test_accepts_valid_packages_and_bumps(self) -> None:
        result = self.run_script(
            {
                "one.md": '---\nsap-server: minor\n"@sam-audio/client-sdk": patch\n---\n\nText.\n',
                "README.md": "---\nsap-server: major\n---\n\nText.\n",
            }
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_rejects_unknown_package(self) -> None:
        result = self.run_script({"bad.md": "---\nnot-a-package: patch\n---\n\nText.\n"})
        self.assertEqual(result.returncode, 1)
        self.assertIn("unknown package", result.stdout)

    def test_rejects_invalid_bump_level(self) -> None:
        result = self.run_script({"bad.md": "---\nsap-server: bogus\n---\n\nText.\n"})
        self.assertEqual(result.returncode, 1)
        self.assertIn("invalid bump level", result.stdout)

    def test_rejects_malformed_and_duplicate_entries(self) -> None:
        malformed = self.run_script({"bad.md": "no front matter\n"})
        self.assertEqual(malformed.returncode, 1)
        self.assertIn("missing front matter", malformed.stdout)

        duplicate = self.run_script(
            {"bad.md": "---\nsap-server: minor\nsap-server: patch\n---\n\nText.\n"}
        )
        self.assertEqual(duplicate.returncode, 1)
        self.assertIn("duplicate package entry", duplicate.stdout)

    def test_missing_changeset_directory_is_valid(self) -> None:
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            (root / "knope.toml").write_text(KNOPE_TOML, encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(SCRIPT), str(root)],
                capture_output=True,
                text=True,
                check=False,
            )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()

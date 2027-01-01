"""Offline tests for third-party notice generation."""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import generate_third_party_notices as notices

SCRIPT = Path(__file__).with_name("generate_third_party_notices.py")

METADATA = {
    "packages": [
        {
            "name": "sap-server",
            "version": "0.1.0",
            "license": "MIT OR Apache-2.0",
            "source": None,
            "repository": None,
        },
        {
            "name": "zeta",
            "version": "1.0.0",
            "license": "MIT",
            "source": "registry+https://github.com/rust-lang/crates.io-index",
            "repository": "https://example.com/zeta",
        },
        {
            "name": "symphonia",
            "version": "0.6.1",
            "license": "MPL-2.0",
            "source": "registry+https://github.com/rust-lang/crates.io-index",
            "repository": "https://github.com/pdeljanov/Symphonia",
        },
        {
            "name": "alpha",
            "version": "2.0.0",
            "license": "Apache-2.0",
            "source": "registry+https://github.com/rust-lang/crates.io-index",
            "repository": None,
        },
    ]
}


class GenerateThirdPartyNoticesTest(unittest.TestCase):
    def run_cli(self, metadata_path: Path, output: Path, *extra: str):
        return subprocess.run(
            [
                sys.executable,
                str(SCRIPT),
                "--metadata",
                str(metadata_path),
                "--output",
                str(output),
                *extra,
            ],
            capture_output=True,
            text=True,
            check=False,
        )

    def test_renders_sorted_table_without_workspace_crates(self) -> None:
        rendered = notices.render_notices(METADATA)
        self.assertNotIn("sap-server", rendered)
        self.assertLess(rendered.index("| alpha |"), rendered.index("| symphonia |"))
        self.assertLess(rendered.index("| symphonia |"), rendered.index("| zeta |"))
        self.assertIn("| alpha | 2.0.0 | Apache-2.0 | https://crates.io/crates/alpha/2.0.0 |", rendered)
        self.assertIn("| zeta | 1.0.0 | MIT | https://example.com/zeta |", rendered)
        self.assertIn("do not edit by hand", rendered)

    def test_mpl_section_lists_repository_and_crate_source(self) -> None:
        rendered = notices.render_notices(METADATA)
        self.assertIn("## MPL-2.0 source", rendered)
        self.assertIn(
            "- `symphonia` 0.6.1: https://github.com/pdeljanov/Symphonia "
            "(crate source: https://crates.io/crates/symphonia/0.6.1)",
            rendered,
        )

    def test_rejects_unlicensed_third_party_crate(self) -> None:
        metadata = {
            "packages": [
                {
                    "name": "mystery",
                    "version": "0.1.0",
                    "license": None,
                    "source": "registry+https://github.com/rust-lang/crates.io-index",
                    "repository": None,
                }
            ]
        }
        with self.assertRaisesRegex(ValueError, "mystery 0.1.0 has no license metadata"):
            notices.render_notices(metadata)

    def test_check_rejects_stale_file_and_accepts_current_file(self) -> None:
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            metadata_path = root / "metadata.json"
            metadata_path.write_text(json.dumps(METADATA), encoding="utf-8")
            output = root / "notices.md"

            missing = self.run_cli(metadata_path, output, "--check")
            self.assertEqual(missing.returncode, 1)

            generated = self.run_cli(metadata_path, output)
            self.assertEqual(generated.returncode, 0, generated.stderr)

            current = self.run_cli(metadata_path, output, "--check")
            self.assertEqual(current.returncode, 0, current.stdout + current.stderr)

            output.write_text("stale\n", encoding="utf-8")
            stale = self.run_cli(metadata_path, output, "--check")
            self.assertEqual(stale.returncode, 1)
            self.assertIn("out of date", stale.stderr)

    def test_cargo_metadata_failure_includes_stderr(self) -> None:
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            fake_bin = root / "bin"
            fake_bin.mkdir()
            cargo = fake_bin / "cargo"
            cargo.write_text("#!/bin/sh\necho 'metadata exploded' >&2\nexit 1\n", encoding="utf-8")
            cargo.chmod(0o755)
            output = root / "notices.md"
            env = os.environ.copy()
            env["PATH"] = f"{fake_bin}{os.pathsep}{env['PATH']}"
            result = subprocess.run(
                [sys.executable, str(SCRIPT), "--output", str(output)],
                capture_output=True,
                text=True,
                check=False,
                env=env,
            )
            self.assertEqual(result.returncode, 1)
            self.assertIn("metadata exploded", result.stderr)


if __name__ == "__main__":
    unittest.main()

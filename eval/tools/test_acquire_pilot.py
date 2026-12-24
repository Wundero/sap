"""Tests for pilot acquisition safeguards."""

import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import acquire_pilot


class ManifestGuardTest(unittest.TestCase):
    def test_refuses_to_overwrite_same_version_with_different_content(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "manifest.json"
            manifest = {"schema": 1, "version": "pilot-3", "items": [{"id": "a"}]}
            acquire_pilot.write_manifest(path, manifest)
            acquire_pilot.write_manifest(path, manifest)

            changed = {"schema": 1, "version": "pilot-3", "items": [{"id": "b"}]}
            with self.assertRaisesRegex(RuntimeError, "already exists"):
                acquire_pilot.write_manifest(path, changed)
            self.assertEqual(json.loads(path.read_text()), manifest)

    def test_refuses_to_overwrite_a_different_version(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "manifest.json"
            acquire_pilot.write_manifest(
                path, {"schema": 1, "version": "pilot-3", "items": []}
            )
            with self.assertRaisesRegex(RuntimeError, "differs"):
                acquire_pilot.write_manifest(
                    path, {"schema": 1, "version": "pilot-4", "items": []}
                )


class RevisionGuardTest(unittest.TestCase):
    def test_audio_url_must_contain_pinned_revision(self):
        revision = "46f28f2503e2ec48f8867a84eef356c70476beab"
        acquire_pilot.require_pinned_audio_url(
            f"https://datasets-server.huggingface.co/cached-assets/x/--/{revision}/--/a.wav",
            revision,
        )
        with self.assertRaisesRegex(RuntimeError, "not pinned"):
            acquire_pilot.require_pinned_audio_url(
                "https://datasets-server.huggingface.co/cached-assets/x/--/other/--/a.wav",
                revision,
            )


if __name__ == "__main__":
    unittest.main()

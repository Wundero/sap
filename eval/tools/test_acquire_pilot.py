"""Tests for corpus acquisition safeguards and format extensions."""

import io
import json
import shutil
import sys
import tempfile
import unittest
import wave
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import acquire_pilot


def synthetic_wav():
    buffer = io.BytesIO()
    with wave.open(buffer, "wb") as wav:
        wav.setnchannels(1)
        wav.setsampwidth(2)
        wav.setframerate(16000)
        wav.writeframes(b"\x00\x00" * 1600)
    return buffer.getvalue()


def source_spec(**overrides):
    source = {
        "id": "example",
        "adapter": "example",
        "url": "https://example.test/source",
        "license": {
            "spdx": "CC-BY-4.0",
            "url": "https://example.test/terms",
            "attribution": "Example",
        },
        "allowed_uses": ["evaluation", "tuning"],
    }
    source.update(overrides)
    return source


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


class AllowedUsesTest(unittest.TestCase):
    def test_source_without_allowed_uses_is_rejected(self):
        with self.assertRaisesRegex(RuntimeError, "allowed_uses"):
            acquire_pilot.validate_sources({"sources": [source_spec(allowed_uses=[])]})

    def test_item_can_narrow_but_not_widen_source_uses(self):
        sources = acquire_pilot.validate_sources({"sources": [source_spec()]})
        acquire_pilot.validate_item_uses(
            {"id": "a", "source_id": "example", "allowed_uses": ["evaluation"]},
            sources,
        )
        with self.assertRaisesRegex(RuntimeError, "widens"):
            acquire_pilot.validate_item_uses(
                {"id": "a", "source_id": "example", "allowed_uses": ["training"]},
                sources,
            )


class VariantAndReferenceTest(unittest.TestCase):
    @unittest.skipUnless(shutil.which("ffmpeg"), "ffmpeg is not installed")
    def test_generates_webm_opus_mp3_and_48khz_variants_from_one_recording(self):
        with tempfile.TemporaryDirectory() as directory:
            data_dir = Path(directory)
            item = {
                "id": "sample",
                "domain": "misc",
                "session": "s1",
                "split": "test",
                "source_id": "example",
                "speaker_count": 1,
                "tags": {"length": "short", "noise": "clean"},
                "audio": {"path": "audio/sample.wav"},
                "source": {"description": "synthetic", "url": "https://example.test"},
                "license": {
                    "spdx": "CC-BY-4.0",
                    "url": "https://example.test/terms",
                    "attribution": "Example",
                },
                "reference": {
                    "kind": "human_verified",
                    "segments": [{"language": "en", "text": "hello"}],
                },
            }
            result = acquire_pilot.write_item(
                data_dir,
                synthetic_wav(),
                item,
                variants=["webm_opus", "mp3", "wav_48k"],
            )
            variants = result["audio"]["variants"]
            self.assertEqual(set(variants), {"webm_opus", "mp3", "wav_48k"})
            for name, variant in variants.items():
                path = data_dir / variant["path"]
                self.assertTrue(path.is_file(), name)
                self.assertEqual(
                    acquire_pilot.sha256(path.read_bytes()), variant["sha256"]
                )
            self.assertEqual(variants["webm_opus"]["format"], "webm_opus")
            self.assertEqual(variants["mp3"]["format"], "mp3")
            self.assertEqual(variants["wav_48k"]["sample_rate_hz"], 48000)
            with wave.open(str(data_dir / variants["wav_48k"]["path"]), "rb") as wav:
                self.assertEqual(wav.getframerate(), 48000)

    def test_reference_text_can_be_externalized_for_fetching(self):
        with tempfile.TemporaryDirectory() as directory:
            data_dir = Path(directory)
            item = {
                "id": "restricted",
                "domain": "misc",
                "session": "s1",
                "split": "test",
                "source_id": "example",
                "audio": {"path": "audio/restricted.wav"},
                "source": {"description": "synthetic", "url": "https://example.test"},
                "license": {
                    "spdx": "LicenseRef-private",
                    "url": "",
                    "attribution": "",
                },
                "reference": {
                    "kind": "human_verified",
                    "segments": [{"language": "en", "text": "secret words"}],
                },
            }
            result = acquire_pilot.write_item(
                data_dir,
                synthetic_wav(),
                item,
                reference_external=True,
                reference_url="https://example.test/references/{id}.json",
            )
            self.assertNotIn("segments", result["reference"])
            file_spec = result["reference"]["file"]
            self.assertEqual(file_spec["url"], "https://example.test/references/restricted.json")
            content = (data_dir / file_spec["path"]).read_bytes()
            self.assertEqual(acquire_pilot.sha256(content), file_spec["sha256"])
            self.assertNotIn("secret words", json.dumps(result))


class AdapterRegistryTest(unittest.TestCase):
    def test_new_source_needs_one_small_adapter(self):
        def adapter(source, data_dir):
            item = {
                "id": "custom-1",
                "domain": "misc",
                "session": "s1",
                "split": "test",
                "source_id": source["id"],
                "allowed_uses": ["evaluation"],
                "tags": {"length": "short"},
                "audio": {"path": "audio/custom-1.wav"},
                "source": {"description": "custom", "url": source["url"]},
                "license": source["license"],
                "reference": {
                    "kind": "human_verified",
                    "segments": [{"language": "de", "text": "hallo"}],
                },
            }
            return [acquire_pilot.write_item(data_dir, synthetic_wav(), item)]

        spec = {
            "corpus_version": "test-1",
            "sources": [source_spec(adapter="custom")],
            "subsets": {"quick": ["custom-1"]},
        }
        original = acquire_pilot.ADAPTERS.get("custom")
        acquire_pilot.ADAPTERS["custom"] = adapter
        try:
            with tempfile.TemporaryDirectory() as directory:
                manifest = acquire_pilot.build_manifest(spec, directory)
        finally:
            if original is None:
                acquire_pilot.ADAPTERS.pop("custom")
            else:
                acquire_pilot.ADAPTERS["custom"] = original
        self.assertEqual(manifest["schema"], 2)
        self.assertEqual(
            manifest["sources"]["example"]["allowed_uses"],
            ["evaluation", "tuning"],
        )
        self.assertEqual(manifest["items"][0]["allowed_uses"], ["evaluation"])
        self.assertEqual(manifest["subsets"]["quick"], ["custom-1"])


if __name__ == "__main__":
    unittest.main()

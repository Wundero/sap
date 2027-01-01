"""Tests for corpus acquisition safeguards and format extensions."""

import io
import json
import shutil
import struct
import sys
import tarfile
import tempfile
import unittest
import urllib.error
import wave
import zipfile
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import acquire_pilot


def synthetic_wav(frames=1600, rate=16000):
    buffer = io.BytesIO()
    with wave.open(buffer, "wb") as wav:
        wav.setnchannels(1)
        wav.setsampwidth(2)
        wav.setframerate(rate)
        wav.writeframes(b"\x00\x00" * frames)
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


class FleursSpeakerHandlingTest(unittest.TestCase):
    def test_tsv_first_column_is_sentence_id_not_speaker(self):
        content = (
            "1620\t111.wav\tFirst sentence\tfirst\ta|b\t1600\tMALE\n"
            "1620\t222.wav\tFirst sentence\tfirst\ta|b\t1600\tFEMALE\n"
        ).encode()
        rows = acquire_pilot.parse_fleurs_tsv(content)
        self.assertEqual(rows[0]["sentence_id"], "1620")
        self.assertEqual(rows[0]["filename"], "111.wav")
        self.assertEqual(rows[1]["gender"], "female")
        selected = acquire_pilot.select_fleurs_rows(rows, 5)
        self.assertEqual(len(selected), 1)

        source = source_spec(
            adapter="fleurs", tags={"length": "short", "noise": "clean"}
        )
        config = {
            "language": "en",
            "config": "en_us",
            "split": "dev",
            "revision": "rev",
            "count": 1,
        }
        one = acquire_pilot.build_fleurs_item(
            source, config, "fleurs-en-01", rows[0], "111.wav", source["license"]
        )
        two = acquire_pilot.build_fleurs_item(
            {
                **source,
                "id": "fleurs-fr",
            },
            {**config, "language": "fr", "config": "fr_fr"},
            "fleurs-fr-01",
            rows[1],
            "222.wav",
            source["license"],
        )
        self.assertEqual(one["session"], "fleurs-en-111")
        self.assertEqual(two["session"], "fleurs-fr-222")
        self.assertNotEqual(one["session"], two["session"])
        self.assertIn("sentence id 1620", one["source"]["description"])
        self.assertNotIn("speaker 1620", one["source"]["description"])
        self.assertEqual(one["speaker_count"], 1)
        self.assertEqual(one["tags"]["extra"]["speech"], ["read"])

    def test_fleurs_download_and_rerun_skips_existing_assets(self):
        archive_buffer = io.BytesIO()
        with tarfile.open(fileobj=archive_buffer, mode="w:gz") as archive:
            for filename in ("111.wav", "222.wav"):
                data = synthetic_wav()
                info = tarfile.TarInfo(f"dev/{filename}")
                info.size = len(data)
                archive.addfile(info, io.BytesIO(data))
        archive_bytes = archive_buffer.getvalue()
        tsv = (
            "1620\t111.wav\tFirst sentence\tfirst\ta|b\t1600\tMALE\n"
            "1621\t222.wav\tSecond sentence\tsecond\tc|d\t1600\tFEMALE\n"
        ).encode()
        source = source_spec(
            id="fleurs",
            adapter="fleurs",
            tags={"length": "short", "noise": "clean"},
            items=[
                {
                    "language": "en",
                    "config": "en_us",
                    "split": "dev",
                    "corpus_split": "dev",
                    "id_prefix": "fleurs-en-dev",
                    "revision": "rev",
                    "count": 2,
                }
            ],
        )
        source["license_review"] = {
            "checked": "2026-12-26",
            "evidence": "https://example.test/license",
            "notes": "reviewed",
        }
        spec = {
            "corpus_version": "test-fleurs-1",
            "require_reviewed_licenses": True,
            "sources": [source],
        }
        with tempfile.TemporaryDirectory() as directory:
            with mock.patch.object(
                acquire_pilot, "fetch_bytes", return_value=tsv
            ), mock.patch.object(
                acquire_pilot,
                "fetch",
                return_value=io.BytesIO(archive_bytes),
            ):
                manifest = acquire_pilot.build_manifest(spec, directory)
            self.assertEqual(
                [item["id"] for item in manifest["items"]],
                ["fleurs-en-dev-01", "fleurs-en-dev-02"],
            )
            self.assertEqual(
                [item["session"] for item in manifest["items"]],
                ["fleurs-en-111", "fleurs-en-222"],
            )
            with mock.patch.object(
                acquire_pilot,
                "fetch_bytes",
                side_effect=AssertionError("should not fetch TSV"),
            ), mock.patch.object(
                acquire_pilot,
                "fetch",
                side_effect=AssertionError("should not fetch archive"),
            ):
                rerun = acquire_pilot.build_manifest(
                    spec, directory, existing_manifest=manifest
                )
            self.assertEqual(rerun, manifest)


class LicenseAndSpecTest(unittest.TestCase):
    def test_license_requires_known_terms_and_review(self):
        with self.assertRaisesRegex(RuntimeError, "non-empty url"):
            acquire_pilot.validate_sources(
                {"sources": [source_spec(license={"spdx": "CC-BY-4.0"})]}
            )
        with self.assertRaisesRegex(RuntimeError, "unverified license"):
            acquire_pilot.validate_sources(
                {
                    "sources": [
                        source_spec(
                            license={
                                "spdx": "NOASSERTION",
                                "url": "https://example.test",
                                "attribution": "x",
                            }
                        )
                    ]
                }
            )
        with self.assertRaisesRegex(RuntimeError, "license_review"):
            acquire_pilot.validate_sources(
                {
                    "require_reviewed_licenses": True,
                    "sources": [source_spec()],
                }
            )
        reviewed = source_spec()
        reviewed["license_review"] = {
            "checked": "2026-12-26",
            "evidence": "https://example.test/terms",
            "notes": "Manually checked",
        }
        acquire_pilot.validate_sources(
            {"require_reviewed_licenses": True, "sources": [reviewed]}
        )

    def test_corpus_spec_is_reviewed_expanded_and_has_long_targets(self):
        path = Path(__file__).resolve().parents[1] / "acquisition/corpus-v1.json"
        spec = json.loads(path.read_text())
        sources = acquire_pilot.validate_sources(spec)
        self.assertIn("fleurs", sources)
        self.assertIn("ami-full", sources)
        self.assertIn("summre", sources)
        self.assertIn("primock57", sources)
        self.assertNotIn("length", sources["summre"].get("tags", {}))
        fleurs = sources["fleurs"]
        counts = {}
        splits = {}
        for config in fleurs["items"]:
            counts[config["language"]] = (
                counts.get(config["language"], 0) + config["count"]
            )
            splits.setdefault(config["language"], set()).add(config["corpus_split"])
        for language in ("en", "fr", "es"):
            self.assertGreater(counts[language], 3)
            self.assertEqual(splits[language], {"dev", "test"})
        targets = acquire_pilot.validate_targets(spec["targets"])
        categories = {entry["category"] for entry in targets}
        for category in (
            "read_speech",
            "conversation_2",
            "conversation_3plus",
            "long_over_1h",
            "long_over_2h",
        ):
            self.assertIn(category, categories)
        long_specs = {
            entry["id"]: entry for entry in spec["composed"]
        }
        self.assertGreaterEqual(
            long_specs["long-en-over-1h"]["min_duration_seconds"], 3600
        )
        self.assertGreaterEqual(
            long_specs["long-en-over-2h"]["min_duration_seconds"], 7200
        )
        known_ids = {
            f"{config.get('id_prefix', 'fleurs-' + config['language'])}-{index:02}"
            for config in fleurs["items"]
            for index in range(1, config["count"] + 1)
        }
        for source in spec["sources"]:
            if source["adapter"] == "fleurs":
                continue
            known_ids.update(item["id"] for item in source.get("items", []))
        known_ids.update(item["id"] for item in spec.get("composed", []))
        for item_id in spec["subsets"]["quick"]:
            self.assertIn(item_id, known_ids)

    def test_corpus_and_pilot_item_ids_do_not_collide(self):
        acquisition = Path(__file__).resolve().parents[1] / "acquisition"

        def spec_item_ids(spec):
            ids = set()
            for source in spec["sources"]:
                if source["adapter"] == "fleurs":
                    for config in source["items"]:
                        prefix = config.get(
                            "id_prefix", f"fleurs-{config['language']}"
                        )
                        ids.update(
                            f"{prefix}-{index:02d}"
                            for index in range(1, config["count"] + 1)
                        )
                else:
                    ids.update(item["id"] for item in source.get("items", []))
            ids.update(item["id"] for item in spec.get("composed", []))
            return ids

        pilot = json.loads((acquisition / "pilot-v3.json").read_text())
        corpus = json.loads((acquisition / "corpus-v1.json").read_text())
        overlap = spec_item_ids(pilot) & spec_item_ids(corpus)
        self.assertEqual(overlap, set())


class SummeAdapterTest(unittest.TestCase):
    def test_short_example_audio_is_labeled_short_not_overridden(self):
        revision = "47cb4ec3437ef5497b6092b8c6d1e0b5b1d86dc0"
        source = source_spec(
            id="summre",
            adapter="summe",
            allowed_uses=["evaluation"],
            tags={"noise": "clean"},
            dataset="linagora/SUMM-RE",
            revision=revision,
            config="example",
            split="train",
            rows={"offset": 0, "length": 10},
            items=[
                {
                    "id": "summre-fr-test-01",
                    "meeting_id": "004c_PAPH",
                    "corpus_split": "test",
                    "domain": "meetings",
                    "reference_external": True,
                }
            ],
        )

        def fake_fetch(url):
            if url.startswith("https://huggingface.co/api/datasets/"):
                return json.dumps({"sha": revision}).encode()
            if "/rows?" in url:
                rows = []
                for speaker in ("A", "B"):
                    rows.append(
                        {
                            "row": {
                                "meeting_id": "004c_PAPH",
                                "speaker_id": speaker,
                                "audio": [
                                    {
                                        "src": (
                                            "https://datasets-server.huggingface.co/"
                                            f"cached-assets/x/--/{revision}/--/"
                                            f"{speaker}.wav"
                                        )
                                    }
                                ],
                                "segments": [
                                    {
                                        "transcript": f"bonjour {speaker}",
                                        "start": 0.0,
                                        "end": 1.0,
                                    }
                                ],
                            }
                        }
                    )
                return json.dumps({"rows": rows}).encode()
            if "/cached-assets/" in url:
                return synthetic_wav()
            raise AssertionError(f"unexpected fetch {url}")

        with tempfile.TemporaryDirectory() as directory:
            with mock.patch.object(
                acquire_pilot, "fetch_bytes", side_effect=fake_fetch
            ), mock.patch.object(
                acquire_pilot,
                "mix_audio_tracks",
                return_value=(1, 100, b"\x00" * (100 * 2 * 302), synthetic_wav()),
            ):
                items = acquire_pilot.acquire_summe(source, directory)
        self.assertEqual(len(items), 1)
        self.assertEqual(items[0]["tags"]["length"], "short")
        self.assertEqual(items[0]["speaker_count"], 2)
        self.assertEqual(items[0]["reference"]["kind"], "human_verified")


class LanguageSpecTest(unittest.TestCase):
    LANGUAGES = [
        "en", "fr", "es", "de", "it", "pt", "nl", "pl", "ru", "sv", "da",
        "fi", "cs", "el", "hu", "ro", "zh", "yue", "ja", "ko", "hi", "ar",
        "tr", "vi", "th", "id", "ms", "fil", "fa", "mk", "bg", "hr", "et",
        "lv", "lt", "mt", "sk", "sl", "uk",
    ]

    def test_corpus_spec_covers_39_fleurs_languages_and_aishell4(self):
        path = Path(__file__).resolve().parents[1] / "acquisition/corpus-v1.json"
        spec = json.loads(path.read_text())
        sources = acquire_pilot.validate_sources(spec)
        fleurs = sources["fleurs"]
        configs = {}
        splits = {}
        new_language_order = []
        for config in fleurs["items"]:
            language = config["language"]
            configs.setdefault(language, set()).add(config["config"])
            splits.setdefault(language, set()).add(config["corpus_split"])
            if language not in ("en", "fr", "es") and language not in new_language_order:
                new_language_order.append(language)
        self.assertEqual(set(configs), set(self.LANGUAGES))
        self.assertEqual(new_language_order[:3], ["zh", "hi", "ko"])
        for language in self.LANGUAGES:
            self.assertEqual(splits[language], {"dev", "test"}, language)
            self.assertEqual(len(configs[language]), 1, language)
        self.assertIn("aishell4", sources)
        aishell = sources["aishell4"]
        self.assertEqual(aishell["license"]["spdx"], "CC-BY-SA-4.0")
        self.assertTrue(aishell["reference_external"])
        self.assertTrue(aishell["items"])
        for item in aishell["items"]:
            self.assertNotIn("reference", item)
            self.assertNotIn("transcript", item)
        self.assertIn("zh", spec["coverage"]["languages"])
        self.assertIn("hi", spec["coverage"]["languages"])
        self.assertIn("ko", spec["coverage"]["languages"])
        targets = {
            (entry["language"], entry["category"]): entry["target"]
            for entry in acquire_pilot.validate_targets(spec["targets"])
        }
        self.assertEqual(targets[("zh", "read_speech")], 8)
        self.assertEqual(targets[("hi", "read_speech")], 8)
        self.assertEqual(targets[("ko", "read_speech")], 8)
        self.assertEqual(targets[("zh", "conversation_3plus")], 1)
        for path in ("README.md", "COVERAGE.md"):
            text = (
                Path(__file__).resolve().parents[1] / path
            ).read_text()
            self.assertIn("AISHELL-4", text, path)
            self.assertIn("CC BY-SA 4.0", text, path)

    def test_adding_a_fleurs_language_needs_no_code_change(self):
        archive_buffer = io.BytesIO()
        with tarfile.open(fileobj=archive_buffer, mode="w:gz") as archive:
            data = synthetic_wav()
            info = tarfile.TarInfo("dev/111.wav")
            info.size = len(data)
            archive.addfile(info, io.BytesIO(data))
        tsv = "1\t111.wav\tHabari yako\thabari yako\ta|b\t1600\tFEMALE\n".encode()
        source = source_spec(
            id="fleurs",
            adapter="fleurs",
            tags={"length": "short", "noise": "clean"},
            items=[
                {
                    "language": "sw",
                    "config": "sw_ke",
                    "split": "dev",
                    "corpus_split": "dev",
                    "id_prefix": "fleurs-sw-dev",
                    "revision": "rev",
                    "count": 1,
                }
            ],
        )
        source["license_review"] = {
            "checked": "2026-12-26",
            "evidence": "https://example.test/license",
            "notes": "reviewed",
        }
        spec = {
            "corpus_version": "test-fleurs-sw-1",
            "require_reviewed_licenses": True,
            "sources": [source],
            "targets": [
                {"language": "sw", "category": "read_speech", "target": 1}
            ],
        }
        with tempfile.TemporaryDirectory() as directory:
            with mock.patch.object(
                acquire_pilot, "fetch_bytes", return_value=tsv
            ), mock.patch.object(
                acquire_pilot,
                "fetch",
                return_value=io.BytesIO(archive_buffer.getvalue()),
            ):
                manifest = acquire_pilot.build_manifest(spec, directory)
            item = manifest["items"][0]
            self.assertEqual(
                item["reference"]["segments"],
                [{"language": "sw", "text": "Habari yako"}],
            )
            report = acquire_pilot.compute_coverage(
                manifest["items"], spec["targets"], directory
            )
            self.assertEqual(report["gaps"], [])


class CoverageTest(unittest.TestCase):
    def item(self, **overrides):
        item = {
            "id": "x",
            "domain": "misc",
            "session": "s",
            "split": "test",
            "origin": "natural",
            "speaker_count": 1,
            "tags": {"length": "short", "noise": "clean", "extra": {}},
            "reference": {
                "kind": "human_verified",
                "segments": [{"language": "en", "text": "hello"}],
            },
        }
        item.update(overrides)
        return item

    def test_reports_gaps_by_language_and_category(self):
        items = [
            self.item(tags={"length": "short", "noise": "clean", "extra": {"speech": ["read"]}}),
            self.item(
                id="conversation",
                speaker_count=2,
                tags={
                    "length": "medium",
                    "noise": "distant",
                    "extra": {"speech": ["conversation"]},
                },
                reference={
                    "kind": "human_verified",
                    "segments": [
                        {"language": "en", "text": "a", "speaker": "A"},
                        {"language": "en", "text": "b", "speaker": "B"},
                    ],
                },
            ),
            self.item(
                id="long",
                domain="long",
                tags={
                    "length": "long",
                    "noise": "clean",
                    "extra": {"duration": ["over_1h", "over_2h"]},
                },
            ),
            self.item(
                id="fr-mixed",
                domain="mixed",
                reference={
                    "kind": "human_verified",
                    "segments": [
                        {"language": "en", "text": "a"},
                        {"language": "fr", "text": "b"},
                    ],
                },
            ),
        ]
        report = acquire_pilot.compute_coverage(
            items,
            [
                {"language": "en", "category": "read_speech", "target": 2},
                {"language": "en", "category": "conversation_2", "target": 1},
                {"language": "en", "category": "conversation_3plus", "target": 1},
                {"language": "en", "category": "long_over_1h", "target": 1},
                {"language": "en", "category": "long_over_2h", "target": 1},
                {"language": "fr", "category": "code_switching", "target": 1},
                {"language": "es", "category": "clinical", "target": 1},
            ],
        )
        by_key = {
            (entry["language"], entry["category"]): entry
            for entry in report["targets"]
        }
        self.assertEqual(by_key[("en", "read_speech")]["actual"], 1)
        self.assertEqual(by_key[("en", "read_speech")]["gap"], 1)
        self.assertEqual(by_key[("en", "conversation_2")]["status"], "met")
        self.assertEqual(by_key[("en", "conversation_3plus")]["gap"], 1)
        self.assertEqual(by_key[("en", "long_over_2h")]["status"], "met")
        self.assertEqual(by_key[("fr", "code_switching")]["status"], "met")
        self.assertEqual(by_key[("es", "clinical")]["gap"], 1)
        self.assertEqual(
            {(gap["language"], gap["category"]) for gap in report["gaps"]},
            {
                ("en", "read_speech"),
                ("en", "conversation_3plus"),
                ("es", "clinical"),
            },
        )
        with self.assertRaisesRegex(RuntimeError, "unknown category"):
            acquire_pilot.validate_targets(
                [{"language": "en", "category": "nope", "target": 1}]
            )


class VerificationTest(unittest.TestCase):
    def make_written_item(self, data_dir, item_id="one"):
        item = {
            "id": item_id,
            "domain": "misc",
            "session": item_id,
            "split": "test",
            "source_id": "example",
            "speaker_count": 1,
            "tags": {"length": "short", "noise": "clean"},
            "audio": {"path": f"audio/{item_id}.wav"},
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
        return acquire_pilot.write_item(data_dir, synthetic_wav(), item)

    def test_verify_assets_detects_missing_and_corrupt_files(self):
        with tempfile.TemporaryDirectory() as directory:
            data_dir = Path(directory)
            item = self.make_written_item(data_dir)
            manifest = {"items": [item]}
            self.assertEqual(
                acquire_pilot.verify_manifest_assets(manifest, data_dir), 1
            )
            (data_dir / item["audio"]["path"]).write_bytes(b"corrupt")
            with self.assertRaisesRegex(RuntimeError, "checksum mismatch"):
                acquire_pilot.verify_manifest_assets(manifest, data_dir)
            (data_dir / item["audio"]["path"]).unlink()
            with self.assertRaisesRegex(RuntimeError, "missing"):
                acquire_pilot.verify_manifest_assets(manifest, data_dir)

    def test_data_dir_inside_repo_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            repo = Path(directory) / "repo"
            repo.mkdir()
            with self.assertRaisesRegex(RuntimeError, "inside the repository"):
                acquire_pilot.require_data_dir_outside_repo(repo / "data", repo)
            acquire_pilot.require_data_dir_outside_repo(
                Path(directory) / "outside", repo
            )

    def test_generated_manifest_checks_sessions_references_and_turns(self):
        base = {
            "id": "one",
            "session": "s1",
            "split": "test",
            "origin": "natural",
            "speaker_count": 1,
            "reference": {
                "kind": "human_verified",
                "segments": [{"language": "en", "text": "hello"}],
            },
        }
        acquire_pilot.validate_generated_manifest({"items": [base]})
        both = {
            **base,
            "id": "two",
            "split": "dev",
        }
        with self.assertRaisesRegex(RuntimeError, "both dev and test"):
            acquire_pilot.validate_generated_manifest({"items": [base, both]})
        model = {
            **base,
            "reference": {"kind": "model_generated", "segments": [{"language": "en", "text": "x"}]},
        }
        with self.assertRaisesRegex(RuntimeError, "human_verified"):
            acquire_pilot.validate_generated_manifest({"items": [model]})
        conversation = {
            **base,
            "speaker_count": 2,
            "reference": {
                "kind": "human_verified",
                "segments": [{"language": "en", "text": "hello"}],
            },
        }
        with self.assertRaisesRegex(RuntimeError, "speaker turns"):
            acquire_pilot.validate_generated_manifest({"items": [conversation]})

    def test_ami_annotations_become_speaker_turns(self):
        xml = (
            '<nite:root xmlns:nite="http://nite.sourceforge.net/">'
            '<w starttime="1.0" endtime="1.4">Hello</w>'
            '<w starttime="1.4" endtime="1.4" punc="true">,</w>'
            '<w starttime="1.8" endtime="2.0">there</w>'
            '<w starttime="10.0" endtime="10.5">next</w>'
            "</nite:root>"
        ).encode()
        buffer = io.BytesIO()
        with zipfile.ZipFile(buffer, "w") as archive:
            archive.writestr("words/ES2002a.A.words.xml", xml)
            archive.writestr("words/ES2002a.B.words.xml", xml)
        with zipfile.ZipFile(io.BytesIO(buffer.getvalue())) as archive:
            segments, speaker_count = acquire_pilot.parse_ami_meeting_segments(
                archive, "ES2002a"
            )
        self.assertEqual(speaker_count, 2)
        self.assertEqual({segment["speaker"] for segment in segments}, {"A", "B"})
        self.assertEqual(segments[0]["start_ms"], 1000)
        self.assertEqual(segments[0]["end_ms"], 2000)
        self.assertEqual(segments[0]["text"], "Hello there")
        self.assertEqual(
            sorted({segment["start_ms"] for segment in segments}),
            [1000, 10000],
        )

    def test_textgrid_parser_keeps_words_and_strips_tags(self):
        content = (
            'xmin = 0 xmax = 10\n'
            'intervals [1]:\n'
            '  xmin = 0 xmax = 1 text = ""\n'
            'intervals [2]:\n'
            '  xmin = 1.0 xmax = 2.5 text = "<UNSURE>Hello</UNSURE> <UNIN/> there"\n'
            '  xmin = 2.5 xmax = 3.0 text = "<INAUDIBLE_SPEECH/>"\n'
        ).encode()
        segments = acquire_pilot.parse_textgrid(content, "Doctor")
        self.assertEqual(len(segments), 1)
        self.assertEqual(segments[0]["text"], "Hello there")
        self.assertEqual(segments[0]["speaker"], "Doctor")
        self.assertEqual(segments[0]["start_ms"], 1000)
        self.assertEqual(segments[0]["end_ms"], 2500)

    def test_composed_short_item_omits_empty_duration_tag(self):
        with tempfile.TemporaryDirectory() as directory:
            data_dir = Path(directory)
            audio = synthetic_wav(frames=1600, rate=16000)
            item = {
                "id": "short",
                "domain": "meetings",
                "session": "s1",
                "split": "test",
                "source_id": "example",
                "speaker_count": 1,
                "tags": {"length": "short", "noise": "clean"},
                "audio": {"path": "audio/short.wav"},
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
            source_item = acquire_pilot.write_item(data_dir, audio, item)
            source = {
                "id": "example",
                "allowed_uses": ["evaluation"],
                "license": item["license"],
                "url": "https://example.test",
            }
            composed = {
                "id": "mixed",
                "session": "mixed",
                "source_id": "example",
                "item_ids": ["short"],
                "domain": "mixed",
                "tags": {"length": "short", "noise": "clean"},
            }
            result = acquire_pilot.acquire_composed(
                composed, [source_item], source, data_dir
            )
            self.assertNotIn("duration", result.get("tags", {}).get("extra", {}))

    @unittest.skipUnless(shutil.which("ffmpeg"), "ffmpeg is not installed")
    def test_mixes_speaker_tracks(self):
        channels, rate, pcm, audio = acquire_pilot.mix_audio_tracks(
            [synthetic_wav(), synthetic_wav()]
        )
        self.assertEqual(channels, 1)
        self.assertEqual(rate, 16000)
        self.assertGreater(len(pcm), 0)
        self.assertGreater(len(audio), 44)

    def test_composed_long_duration_tags_and_offsets(self):
        with tempfile.TemporaryDirectory() as directory:
            data_dir = Path(directory)
            long_audio = synthetic_wav(frames=360100, rate=100)
            item = {
                "id": "meeting",
                "domain": "meetings",
                "session": "s1",
                "split": "test",
                "source_id": "example",
                "speaker_count": 2,
                "tags": {"length": "long", "noise": "clean"},
                "audio": {"path": "audio/meeting.wav"},
                "source": {"description": "synthetic", "url": "https://example.test"},
                "license": {
                    "spdx": "CC-BY-4.0",
                    "url": "https://example.test/terms",
                    "attribution": "Example",
                },
                "reference": {
                    "kind": "human_verified",
                    "segments": [
                        {
                            "language": "en",
                            "text": "a",
                            "speaker": "A",
                            "start_ms": 0,
                            "end_ms": 1000,
                        },
                        {
                            "language": "en",
                            "text": "b",
                            "speaker": "B",
                            "start_ms": 1000,
                            "end_ms": 2000,
                        },
                    ],
                },
            }
            source_item = acquire_pilot.write_item(data_dir, long_audio, item)
            source = {
                "id": "example",
                "allowed_uses": ["evaluation"],
                "license": item["license"],
                "url": "https://example.test",
            }
            composed = {
                "id": "long",
                "session": "long",
                "source_id": "example",
                "item_ids": ["meeting"],
                "repeat": 2,
                "min_duration_seconds": 7200,
                "domain": "long",
                "speaker_count": 2,
                "tags": {"length": "long", "noise": "clean"},
            }
            result = acquire_pilot.acquire_composed(
                composed, [source_item], source, data_dir
            )
            self.assertIn("over_1h", result["tags"]["extra"]["duration"])
            self.assertIn("over_2h", result["tags"]["extra"]["duration"])
            self.assertEqual(len(result["reference"]["segments"]), 4)
            self.assertEqual(
                result["reference"]["segments"][2]["start_ms"], 3601250
            )
            self.assertEqual(result["reference"]["segments"][2]["speaker"], "A")
            with self.assertRaisesRegex(RuntimeError, "below required"):
                acquire_pilot.acquire_composed(
                    {
                        **composed,
                        "id": "too-short",
                        "min_duration_seconds": 999999,
                    },
                    [source_item],
                    source,
                    data_dir,
                )


class Aishell4Test(unittest.TestCase):
    TEXTGRID = (
        'File type = "ooTextFile"\n'
        'Object class = "TextGrid"\n'
        'xmin = 0\n'
        'xmax = 120\n'
        'tiers? <exists>\n'
        'size = 2\n'
        'item []:\n'
        '    item [1]:\n'
        '        class = "IntervalTier"\n'
        '        name = "001-M"\n'
        '        xmin = 0\n'
        '        xmax = 120\n'
        '        intervals: size = 3\n'
        '        intervals [1]:\n'
        '            xmin = 0\n'
        '            xmax = 1\n'
        '            text = ""\n'
        '        intervals [2]:\n'
        '            xmin = 1.0\n'
        '            xmax = 2.5\n'
        '            text = "你好<sil>世界，<$>欢迎"\n'
        '        intervals [3]:\n'
        '            xmin = 2.5\n'
        '            xmax = 3.0\n'
        '            text = "<laugh>"\n'
        '    item [2]:\n'
        '        class = "IntervalTier"\n'
        '        name = "002-M"\n'
        '        xmin = 0\n'
        '        xmax = 120\n'
        '        intervals: size = 1\n'
        '        intervals [1]:\n'
        '            xmin = 4.0\n'
        '            xmax = 5.25\n'
        '            text = "好的"\n'
    ).encode()

    def test_parses_speaker_tiers_and_strips_non_speech_markers(self):
        segments, speaker_count = acquire_pilot.parse_aishell_textgrid(self.TEXTGRID)
        self.assertEqual(speaker_count, 2)
        self.assertEqual(
            [segment["speaker"] for segment in segments], ["001-M", "002-M"]
        )
        self.assertEqual(segments[0]["language"], "zh")
        self.assertEqual(segments[0]["text"], "你好世界，欢迎")
        self.assertEqual(segments[0]["start_ms"], 1000)
        self.assertEqual(segments[0]["end_ms"], 2500)
        self.assertEqual(segments[1]["text"], "好的")

    def test_adapter_streams_archive_and_externalizes_references(self):
        archive_buffer = io.BytesIO()
        with tarfile.open(fileobj=archive_buffer, mode="w:gz") as archive:
            textgrid = self.TEXTGRID
            info = tarfile.TarInfo("test/TextGrid/M_R003S01C01.TextGrid")
            info.size = len(textgrid)
            archive.addfile(info, io.BytesIO(textgrid))
            audio = b"fake flac bytes"
            info = tarfile.TarInfo("test/wav/M_R003S01C01.flac")
            info.size = len(audio)
            archive.addfile(info, io.BytesIO(audio))
        archive_bytes = archive_buffer.getvalue()
        source = source_spec(
            id="aishell4",
            adapter="aishell4",
            url="https://openslr.org/111/",
            archive_url="https://openslr.org/resources/111/test.tar.gz",
            reference_external=True,
            license={
                "spdx": "CC-BY-SA-4.0",
                "url": "https://creativecommons.org/licenses/by-sa/4.0/",
                "attribution": "AISHELL-4, CC BY-SA 4.0",
            },
            items=[
                {
                    "id": "aishell4-zh-test-01",
                    "meeting": "M_R003S01C01",
                    "corpus_split": "test",
                }
            ],
        )
        source["license_review"] = {
            "checked": "2026-12-26",
            "evidence": "https://openslr.org/111/",
            "notes": "CC BY-SA 4.0; test archive has manual TextGrid transcripts",
        }
        spec = {
            "corpus_version": "test-aishell4-1",
            "require_reviewed_licenses": True,
            "sources": [source],
        }
        decoded = acquire_pilot.transcode_to_pcm16(synthetic_wav())
        with tempfile.TemporaryDirectory() as directory:
            with mock.patch.object(
                acquire_pilot,
                "fetch",
                return_value=io.BytesIO(archive_bytes),
            ), mock.patch.object(
                acquire_pilot,
                "decode_channel0_file",
                return_value=decoded,
            ):
                manifest = acquire_pilot.build_manifest(spec, directory)
            item = manifest["items"][0]
            self.assertEqual(item["source_id"], "aishell4")
            self.assertEqual(item["license"]["spdx"], "CC-BY-SA-4.0")
            self.assertEqual(item["speaker_count"], 2)
            self.assertEqual(item["reference"]["kind"], "human_verified")
            self.assertNotIn("segments", item["reference"])
            file_spec = item["reference"]["file"]
            text = (Path(directory) / file_spec["path"]).read_text()
            self.assertIn("你好世界", text)
            self.assertNotIn("你好世界", json.dumps(manifest, ensure_ascii=False))
            self.assertEqual(
                acquire_pilot.sha256(
                    (Path(directory) / file_spec["path"]).read_bytes()
                ),
                file_spec["sha256"],
            )
            with mock.patch.object(
                acquire_pilot,
                "fetch",
                side_effect=AssertionError("should not fetch archive"),
            ):
                rerun = acquire_pilot.build_manifest(
                    spec, directory, existing_manifest=manifest
                )
            self.assertEqual(rerun, manifest)

    @unittest.skipUnless(shutil.which("ffmpeg"), "ffmpeg is not installed")
    def test_decodes_first_channel_to_mono_pcm16(self):
        buffer = io.BytesIO()
        with wave.open(buffer, "wb") as wav:
            wav.setnchannels(2)
            wav.setsampwidth(2)
            wav.setframerate(16000)
            wav.writeframes(
                b"".join(
                    struct.pack("<hh", 12000, 0) for _ in range(800)
                )
            )
        channels, rate, pcm, audio = acquire_pilot.decode_channel0_bytes(
            buffer.getvalue(), ".wav"
        )
        self.assertEqual(channels, 1)
        self.assertEqual(rate, 16000)
        self.assertGreater(len(audio), 44)
        first = struct.unpack_from("<h", pcm, 0)[0]
        self.assertGreater(first, 10000)


class AccuracyCorpusTest(unittest.TestCase):
    def source_item(self, data_dir, item_id="fleurs-en-test-03", split="test"):
        item = {
            "id": item_id,
            "domain": "misc",
            "session": "fleurs-en-source",
            "split": split,
            "source_id": "fleurs",
            "speaker_count": 1,
            "tags": {"length": "short", "noise": "clean", "extra": {"speech": ["read"]}},
            "audio": {"path": f"audio/{item_id}.wav"},
            "source": {"description": "synthetic source", "url": "https://example.test"},
            "license": {
                "spdx": "CC-BY-4.0",
                "url": "https://example.test/terms",
                "attribution": "Example",
            },
            "reference": {
                "kind": "human_verified",
                "segments": [{"language": "en", "text": "hello world"}],
            },
        }
        return acquire_pilot.write_item(data_dir, synthetic_wav(), item)

    def test_derived_noisy_and_speakerphone_keep_source_session_and_provenance(self):
        with tempfile.TemporaryDirectory() as directory:
            data_dir = Path(directory)
            source_item = self.source_item(data_dir)
            source = {
                "id": "fleurs",
                "allowed_uses": ["evaluation"],
                "license": source_item["license"],
                "url": "https://example.test",
            }
            spec = {
                "id": "en-noisy-derived-01",
                "source_id": "fleurs",
                "item_id": "fleurs-en-test-03",
                "transform": "noisy",
                "domain": "misc",
                "corpus_split": "test",
                "tags": {"length": "short", "noise": "noisy"},
            }
            with mock.patch.object(
                acquire_pilot,
                "transform_audio",
                return_value=synthetic_wav(),
            ) as transform:
                result = acquire_pilot.acquire_derived(
                    spec, [source_item], source, data_dir
                )
            transform.assert_called_once()
            self.assertEqual(result["session"], source_item["session"])
            self.assertEqual(result["origin"], "composed")
            self.assertEqual(result["tags"]["noise"], "noisy")
            self.assertIn("synthetic_noise", result["tags"]["extra"]["derivation"])
            self.assertIn("fleurs-en-test-03", result["tags"]["extra"]["derived_from"])
            self.assertEqual(result["reference"]["segments"], source_item["reference"]["segments"])
            self.assertIn("synthetic pink room-noise", result["source"]["description"])

            speaker = {
                **spec,
                "id": "en-speakerphone-derived-01",
                "transform": "speakerphone",
                "tags": {"length": "short", "noise": "speakerphone"},
            }
            with mock.patch.object(
                acquire_pilot,
                "transform_audio",
                return_value=synthetic_wav(),
            ):
                result = acquire_pilot.acquire_derived(
                    speaker, [source_item], source, data_dir
                )
            self.assertEqual(result["tags"]["noise"], "speakerphone")
            self.assertIn("simulated_speakerphone", result["tags"]["extra"]["microphone"])
            self.assertIn("speakerphone_simulated", result["tags"]["extra"]["derivation"])

            crossing = {**spec, "id": "bad", "corpus_split": "dev"}
            with self.assertRaisesRegex(RuntimeError, "across dev and test"):
                acquire_pilot.acquire_derived(
                    crossing, [source_item], source, data_dir
                )

    @unittest.skipUnless(shutil.which("ffmpeg"), "ffmpeg is not installed")
    def test_transforms_produce_mono_pcm16_wavs(self):
        for name in ("noisy", "speakerphone"):
            result = acquire_pilot.transform_audio(synthetic_wav(), name)
            with wave.open(io.BytesIO(result), "rb") as wav:
                self.assertEqual(wav.getnchannels(), 1)
                self.assertEqual(wav.getframerate(), 16000)
                self.assertEqual(wav.getsampwidth(), 2)
                self.assertGreater(wav.getnframes(), 0)

    def test_composed_items_cannot_cross_splits_and_reuse_session_for_single_source(self):
        with tempfile.TemporaryDirectory() as directory:
            data_dir = Path(directory)
            source_item = self.source_item(data_dir)
            source = {
                "id": "fleurs",
                "allowed_uses": ["evaluation"],
                "license": source_item["license"],
                "url": "https://example.test",
            }
            long_item = {
                "id": "repeat",
                "session": "must-not-be-independent",
                "source_id": "fleurs",
                "item_ids": ["fleurs-en-test-03"],
                "repeat": 1,
                "domain": "long",
                "speaker_count": 1,
                "tags": {"length": "short", "noise": "clean"},
            }
            result = acquire_pilot.acquire_composed(
                long_item, [source_item], source, data_dir
            )
            self.assertEqual(result["session"], source_item["session"])
            crossing = {**long_item, "id": "cross", "corpus_split": "dev"}
            with self.assertRaisesRegex(RuntimeError, "crosses dev and test"):
                acquire_pilot.acquire_composed(
                    crossing, [source_item], source, data_dir
                )

    def test_therapy_style_audio_requires_synthetic_acted_or_permitted_source(self):
        base = {
            "id": "therapy-one",
            "session": "s1",
            "split": "test",
            "origin": "natural",
            "speaker_count": 1,
            "domain": "therapy",
            "tags": {"extra": {}},
            "reference": {
                "kind": "human_verified",
                "segments": [{"language": "en", "text": "hello"}],
            },
        }
        with self.assertRaisesRegex(RuntimeError, "synthetic, acted, or explicitly permitted"):
            acquire_pilot.validate_generated_manifest({"items": [base]})
        acted = {
            **base,
            "tags": {"extra": {"recording_source": ["acted_mock"]}},
        }
        acquire_pilot.validate_generated_manifest({"items": [acted]})
        permitted = {
            **base,
            "tags": {"extra": {"consent": ["explicit_permission"]}},
        }
        acquire_pilot.validate_generated_manifest({"items": [permitted]})

    def test_offset_selects_different_fleurs_sentences(self):
        rows = [
            {"sentence_id": str(index), "filename": f"{index}.wav", "text": "x"}
            for index in range(5)
        ]
        self.assertEqual(
            [row["sentence_id"] for row in acquire_pilot.select_fleurs_rows(rows, 2, offset=2)],
            ["2", "3"],
        )

    def test_speakerphone_and_noisy_derived_items_meet_targets(self):
        items = [
            {
                "id": "noisy",
                "domain": "misc",
                "session": "s",
                "split": "test",
                "origin": "composed",
                "speaker_count": 1,
                "tags": {"noise": "noisy", "extra": {"derivation": ["synthetic_noise"]}},
                "reference": {
                    "kind": "human_verified",
                    "segments": [{"language": "en", "text": "hello"}],
                },
            },
            {
                "id": "speakerphone",
                "domain": "misc",
                "session": "s",
                "split": "test",
                "origin": "composed",
                "speaker_count": 1,
                "tags": {
                    "noise": "speakerphone",
                    "extra": {"microphone": ["simulated_speakerphone"]},
                },
                "reference": {
                    "kind": "human_verified",
                    "segments": [{"language": "en", "text": "hello"}],
                },
            },
        ]
        report = acquire_pilot.compute_coverage(
            items,
            [
                {"language": "en", "category": "noisy", "target": 1},
                {"language": "en", "category": "speakerphone", "target": 1},
            ],
        )
        self.assertEqual(report["gaps"], [])

    def test_corpus_spec_has_independent_mixed_clips_and_derived_coverage(self):
        path = Path(__file__).resolve().parents[1] / "acquisition/corpus-v1.json"
        spec = json.loads(path.read_text())
        fleurs = next(source for source in spec["sources"] if source["id"] == "fleurs")
        mixed_ids = {f"fleurs-{lang}-mixed-01" for lang in ("en", "fr", "es")}
        mixed_configs = [
            config
            for config in fleurs["items"]
            if config.get("id_prefix", "").endswith("-mixed")
        ]
        self.assertEqual({config["id_prefix"] for config in mixed_configs}, {
            "fleurs-en-mixed", "fleurs-fr-mixed", "fleurs-es-mixed"
        })
        for config in mixed_configs:
            self.assertGreaterEqual(config.get("offset", 0), 12)
        mixed = next(
            item for item in spec["composed"] if item["id"] == "mixed-en-fr-es-v1-001"
        )
        self.assertEqual(set(mixed["item_ids"]), mixed_ids)
        transforms = {item["transform"] for item in spec.get("derived", [])}
        self.assertEqual(transforms, {"noisy", "speakerphone"})
        targets = {
            (entry["language"], entry["category"])
            for entry in spec["targets"]
        }
        for language in ("en", "fr", "es"):
            self.assertIn((language, "noisy"), targets)
            self.assertIn((language, "speakerphone"), targets)
        primock = next(source for source in spec["sources"] if source["id"] == "primock57")
        for item in primock["items"]:
            self.assertEqual(item.get("domain"), "therapy")


class FetchRetryTest(unittest.TestCase):
    def test_retries_transient_503_and_eventually_succeeds(self):
        attempts = 0
        original_urlopen = acquire_pilot.urllib.request.urlopen
        original_sleep = acquire_pilot.time.sleep

        class Response(io.BytesIO):
            def __enter__(self):
                return self

            def __exit__(self, *args):
                self.close()

        def fake_urlopen(request, timeout=120):
            nonlocal attempts
            attempts += 1
            if attempts < 3:
                raise urllib.error.HTTPError(
                    request.full_url, 503, "Service Unavailable", {}, None
                )
            return Response(b"ok")

        acquire_pilot.urllib.request.urlopen = fake_urlopen
        acquire_pilot.time.sleep = lambda _: None
        try:
            self.assertEqual(
                acquire_pilot.fetch_bytes("https://example.test/file"), b"ok"
            )
        finally:
            acquire_pilot.urllib.request.urlopen = original_urlopen
            acquire_pilot.time.sleep = original_sleep
        self.assertEqual(attempts, 3)

    def test_does_not_retry_non_transient_http_errors(self):
        attempts = 0
        original_urlopen = acquire_pilot.urllib.request.urlopen

        def fake_urlopen(request, timeout=120):
            nonlocal attempts
            attempts += 1
            raise urllib.error.HTTPError(
                request.full_url, 404, "Not Found", {}, None
            )

        acquire_pilot.urllib.request.urlopen = fake_urlopen
        try:
            with self.assertRaises(urllib.error.HTTPError):
                acquire_pilot.fetch_bytes("https://example.test/file")
        finally:
            acquire_pilot.urllib.request.urlopen = original_urlopen
        self.assertEqual(attempts, 1)


class CheckpointResumeTest(unittest.TestCase):
    def test_build_manifest_checkpoints_completed_items_and_resumes(self):
        def item(item_id):
            return {
                "id": item_id,
                "domain": "misc",
                "session": f"session-{item_id}",
                "split": "test",
                "source_id": "custom",
                "allowed_uses": ["evaluation"],
                "tags": {"length": "short"},
                "audio": {"path": f"audio/{item_id}.wav"},
                "source": {"description": "custom", "url": "https://example.test"},
                "license": {
                    "spdx": "CC-BY-4.0",
                    "url": "https://example.test/terms",
                    "attribution": "Example",
                },
                "reference": {
                    "kind": "human_verified",
                    "segments": [{"language": "de", "text": "hallo"}],
                },
            }

        fail_once = {"pending": True}

        def adapter(source, data_dir):
            items = []
            for item_id in ("custom-1", "custom-2"):
                cached = acquire_pilot.cached_item(
                    item_id,
                    data_dir,
                    source_id="custom",
                    description_parts=("custom",),
                )
                if cached is not None:
                    items.append(cached)
                    continue
                if item_id == "custom-2" and fail_once["pending"]:
                    fail_once["pending"] = False
                    raise RuntimeError("transient source failure")
                items.append(
                    acquire_pilot.write_item(data_dir, synthetic_wav(), item(item_id))
                )
            return items

        spec = {
            "corpus_version": "test-checkpoint-1",
            "sources": [source_spec(id="custom", adapter="custom")],
        }
        original = acquire_pilot.ADAPTERS.get("custom")
        acquire_pilot.ADAPTERS["custom"] = adapter
        try:
            with tempfile.TemporaryDirectory() as directory:
                data_dir = Path(directory) / "data"
                data_dir.mkdir()
                checkpoint = Path(directory) / "checkpoint.json"
                with self.assertRaisesRegex(RuntimeError, "transient source failure"):
                    acquire_pilot.build_manifest(
                        spec, data_dir, checkpoint_path=checkpoint
                    )
                saved = json.loads(checkpoint.read_text())
                self.assertEqual([entry["id"] for entry in saved["items"]], ["custom-1"])
                manifest = acquire_pilot.build_manifest(
                    spec,
                    data_dir,
                    existing_manifest=saved,
                    checkpoint_path=checkpoint,
                )
                self.assertEqual(
                    [entry["id"] for entry in manifest["items"]],
                    ["custom-1", "custom-2"],
                )
        finally:
            if original is None:
                acquire_pilot.ADAPTERS.pop("custom", None)
            else:
                acquire_pilot.ADAPTERS["custom"] = original


class ArchiveMirrorTest(unittest.TestCase):
    def test_read_tar_members_extracts_only_wanted_members(self):
        buffer = io.BytesIO()
        with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
            for name, payload in (
                ("a/one.wav", b"one"),
                ("b/two.wav", b"two"),
            ):
                info = tarfile.TarInfo(name)
                info.size = len(payload)
                archive.addfile(info, io.BytesIO(payload))
        buffer.seek(0)
        found = acquire_pilot.read_tar_members(buffer, {"b/two.wav"})
        self.assertEqual(found, {"b/two.wav": b"two"})




class SyntheticKeytermCorpusTest(unittest.TestCase):
    def keyterm_source(self):
        return source_spec(
            id="synthetic_keyterms",
            adapter="synthetic_keyterms",
            license={
                "spdx": "LicenseRef-synthetic",
                "url": "https://example.test/synthetic-terms",
                "attribution": "Synthetic key-term fixture, no real patient data",
            },
            allowed_uses=["evaluation", "tuning", "training"],
            items=[
                {
                    "id": "kt-en-term-01",
                    "language": "en",
                    "kind": "term",
                    "terms": [{"term": "metformin", "alternates": ["metformine"]}],
                    "text": "Take metformin with food.",
                    "split": "test",
                    "noise": "clean",
                    "audio": "tone",
                },
                {
                    "id": "kt-fr-distractor-01",
                    "language": "fr",
                    "kind": "distractor",
                    "terms": [{"term": "metformine", "alternates": []}],
                    "text": "Mets fort mince avant le repas.",
                    "split": "dev",
                    "noise": "noisy",
                    "audio": "noise",
                },
            ],
        )

    def test_adapter_writes_deterministic_placeholder_audio_and_keyterms_metadata(self):
        with tempfile.TemporaryDirectory() as directory:
            data_dir = Path(directory)
            source = self.keyterm_source()
            items = acquire_pilot.acquire_synthetic_keyterms(source, data_dir)
            self.assertEqual([item["id"] for item in items], ["kt-en-term-01", "kt-fr-distractor-01"])
            first = items[0]
            self.assertEqual(first["keyterms"]["kind"], "term")
            self.assertEqual(first["keyterms"]["terms"][0]["term"], "metformin")
            self.assertEqual(first["keyterms"]["terms"][0]["alternates"], ["metformine"])
            self.assertEqual(first["reference"]["segments"][0]["text"], "Take metformin with food.")
            self.assertEqual(first["reference"]["kind"], "model_generated")
            self.assertIn("synthetic", first["tags"]["extra"]["recording_source"])
            self.assertIn("placeholder_audio", first["tags"]["extra"])
            path = data_dir / first["audio"]["path"]
            self.assertTrue(path.is_file())
            params, _ = acquire_pilot.read_wave(path)
            self.assertEqual(params, (1, 2, 16000))
            self.assertLess(path.stat().st_size, 64_000)
            second_items = acquire_pilot.acquire_synthetic_keyterms(source, data_dir)
            self.assertEqual(second_items[0]["audio"]["sha256"], first["audio"]["sha256"])
            self.assertEqual(second_items[1]["audio"]["sha256"], items[1]["audio"]["sha256"])

    def test_adapter_uses_local_reviewed_clip_when_present(self):
        with tempfile.TemporaryDirectory() as directory:
            data_dir = Path(directory)
            clips = data_dir / "clips"
            clips.mkdir()
            wav = synthetic_wav(frames=3200)
            (clips / "kt-en-term-01.wav").write_bytes(wav)
            items = acquire_pilot.acquire_synthetic_keyterms(self.keyterm_source(), data_dir)
            self.assertEqual(items[0]["audio"]["sha256"], acquire_pilot.sha256(wav))
            self.assertEqual(items[0]["reference"]["kind"], "human_verified")
            self.assertNotIn("placeholder_audio", items[0]["tags"]["extra"])

    def test_generated_manifest_rejects_invalid_keyterms_metadata(self):
        with tempfile.TemporaryDirectory() as directory:
            data_dir = Path(directory)
            source = self.keyterm_source()
            acquires = acquire_pilot.acquire_synthetic_keyterms(source, data_dir)
            manifest = {
                "schema": 2,
                "version": "test",
                "sources": {"synthetic_keyterms": {"allowed_uses": ["evaluation"]}},
                "items": acquires,
            }
            acquire_pilot.validate_generated_manifest(manifest, data_dir)

            spoken = json.loads(json.dumps(manifest))
            spoken["items"][1]["reference"]["segments"][0]["text"] = "metformine maintenant"
            with self.assertRaisesRegex(RuntimeError, "distractor"):
                acquire_pilot.validate_generated_manifest(spoken, data_dir)

            empty = json.loads(json.dumps(manifest))
            empty["items"][0]["keyterms"]["terms"] = []
            with self.assertRaisesRegex(RuntimeError, "terms"):
                acquire_pilot.validate_generated_manifest(empty, data_dir)

            bad_kind = json.loads(json.dumps(manifest))
            bad_kind["items"][0]["keyterms"]["kind"] = "other"
            with self.assertRaisesRegex(RuntimeError, "kind"):
                acquire_pilot.validate_generated_manifest(bad_kind, data_dir)

            duplicate_alternate = json.loads(json.dumps(manifest))
            duplicate_alternate["items"][0]["keyterms"]["terms"][0]["alternates"] = [
                "metformine",
                "METFORMINE",
            ]
            with self.assertRaisesRegex(RuntimeError, "alternate"):
                acquire_pilot.validate_generated_manifest(duplicate_alternate, data_dir)

            too_many_chars = json.loads(json.dumps(manifest))
            too_many_chars["items"][0]["keyterms"]["terms"] = [
                {"term": f"{index:02}" + "x" * 118, "alternates": []}
                for index in range(20)
            ]
            with self.assertRaisesRegex(RuntimeError, "total length"):
                acquire_pilot.validate_generated_manifest(too_many_chars, data_dir)

            placeholder_human = json.loads(json.dumps(manifest))
            placeholder_human["items"][0]["reference"]["kind"] = "human_verified"
            with self.assertRaisesRegex(RuntimeError, "placeholder"):
                acquire_pilot.validate_generated_manifest(placeholder_human, data_dir)

    def test_distractor_validation_normalizes_like_rust(self):
        for language, term, text in [
            ("en", "dont", "Don't"),
            ("en", "don't", "dont"),
            ("en", "cafe", "Café"),
            ("en", "café", "cafe"),
        ]:
            with self.subTest(language=language, term=term, text=text):
                item = {
                    "id": "kt-distractor",
                    "keyterms": {"kind": "distractor", "terms": [term]},
                }
                with self.assertRaisesRegex(RuntimeError, "distractor"):
                    acquire_pilot.validate_keyterms_item(
                        item, [{"language": language, "text": text}]
                    )
        acquire_pilot.validate_keyterms_item(
            {
                "id": "kt-distractor",
                "keyterms": {"kind": "distractor", "terms": ["cafe"]},
            },
            [{"language": "fr", "text": "café"}],
        )

    def test_keyterms_spec_covers_en_fr_es_terms_distractors_and_noise_silence(self):
        repo = Path(__file__).resolve().parents[2]
        spec = json.loads((repo / "eval/acquisition/keyterms-v1.json").read_text())
        manifest = json.loads((repo / "eval/corpus/keyterms-v1.json").read_text())
        for document in (spec, manifest):
            items = list(document.get("items", []))
            if "sources" in document:
                sources = document["sources"]
                if isinstance(sources, dict):
                    sources = list(sources.values())
                for source in sources:
                    if isinstance(source, dict):
                        items.extend(source.get("items", []))
            languages = set()
            kinds = set()
            noises = set()
            for item in items:
                metadata = item["keyterms"]
                kinds.add(metadata["kind"])
                if item.get("language"):
                    languages.add(item["language"])
                for segment in item.get("reference", {}).get("segments", []):
                    languages.add(segment["language"])
                noises.add(
                    (item.get("tags") or {}).get("noise", item.get("noise", "clean"))
                )
                for entry in metadata["terms"]:
                    self.assertTrue(entry["term"].strip())
            self.assertTrue({"en", "fr", "es"} <= languages, languages)
            self.assertEqual(kinds, {"term", "distractor"})
            self.assertTrue({"clean", "noisy", "silence"} <= noises, noises)
        self.assertEqual(manifest["version"], spec["corpus_version"])
        for item in manifest["items"]:
            self.assertNotIn("url", item["audio"])
            self.assertEqual(item["reference"]["kind"], "model_generated")
            self.assertIn("placeholder_audio", item["tags"]["extra"])
        names = {"Mara Solis", "Camille Laurent", "Lucía Navarro"}
        for item in manifest["items"]:
            if item["id"].endswith("term-02"):
                terms = item["keyterms"]["terms"]
                self.assertTrue(any(entry["term"] in names for entry in terms), item["id"])
                for entry in terms:
                    for alternate in entry.get("alternates", []):
                        self.assertNotIn(alternate, names)
        # A model_generated placeholder is excluded from metrics until a reviewed clip replaces it.
        self.assertTrue(all(item["reference"]["kind"] != "human_verified" for item in manifest["items"]))


if __name__ == "__main__":
    unittest.main()

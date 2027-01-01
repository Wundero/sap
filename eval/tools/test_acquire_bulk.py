"""Tests for bulk training-corpus acquisition spec validation and export safeguards."""

import contextlib
import io
import json
import shutil
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import acquire_bulk
import acquire_pilot

REPO_EVAL = Path(__file__).resolve().parents[1]
SPEC_PATH = REPO_EVAL / "acquisition" / "training-v1.json"


def complete_review(status="approved"):
    return {
        "checked": "2026-12-30",
        "evidence": "https://example.test/terms",
        "notes": "Reviewed for tests.",
        "status": status,
    }


def source_spec(**overrides):
    source = {
        "id": "example",
        "name": "Example",
        "url": "https://example.test/source",
        "adapter": "hf_shards",
        "revision": "a" * 40,
        "license": {
            "spdx": "CC-BY-4.0",
            "url": "https://creativecommons.org/licenses/by/4.0/",
            "attribution": "Example corpus, CC BY 4.0",
        },
        "license_review": complete_review(),
        "allowed_uses": ["evaluation", "tuning", "training", "speaker_identification"],
        "transcript_type": "human",
        "languages": {
            "en": {
                "hours": 10,
                "bytes": 1000,
                "cap_hours": 5,
                "cap_bytes": 500,
                "enabled": True,
            },
            "fr": {
                "hours": 10,
                "bytes": 1000,
                "cap_hours": 5,
                "cap_bytes": 500,
                "enabled": True,
            },
            "es": {
                "hours": 10,
                "bytes": 1000,
                "cap_hours": 5,
                "cap_bytes": 500,
                "enabled": True,
            },
        },
    }
    source.update(overrides)
    return source


def spec_fixture(**overrides):
    spec = {
        "spec_version": "test-1",
        "data_dir": "/srv/sap-eval/test-training",
        "output_dir": "/srv/sap-eval/test-training/export",
        "enabled_languages": ["en", "fr", "es"],
        "license_policy": {
            "auto_approved": list(acquire_pilot.APPROVED_LICENSES),
            "otherwise": "needs_review",
        },
        "max_disk_bytes": 10_000,
        "disk_headroom_ratio": 1.0,
        "shard_max_entries": 2,
        "sources": [source_spec()],
    }
    spec.update(overrides)
    return spec


def manifest_item(
    item_id,
    session,
    split="dev",
    source_id="example",
    language="en",
    text="hello world",
    allowed_uses=None,
    video_id=None,
    extra_tags=None,
    audio_sha=None,
    kind="human_verified",
):
    item = {
        "id": item_id,
        "domain": "misc",
        "session": session,
        "split": split,
        "access": "public",
        "origin": "natural",
        "source_id": source_id,
        "speaker_count": 1,
        "tags": {"length": "short", "noise": "clean"},
        "audio": {
            "path": f"audio/{item_id}.wav",
            "url": f"https://example.test/{item_id}.wav",
            "sha256": audio_sha or ("0" * 63 + "1"),
        },
        "source": {"description": "synthetic", "url": "https://example.test"},
        "license": {
            "spdx": "CC-BY-4.0",
            "url": "https://creativecommons.org/licenses/by/4.0/",
            "attribution": "Example corpus, CC BY 4.0",
        },
        "reference": {
            "kind": kind,
            "segments": [{"language": language, "text": text}],
        },
    }
    if allowed_uses is not None:
        item["allowed_uses"] = allowed_uses
    if video_id is not None:
        item["video_id"] = video_id
    if extra_tags:
        item["tags"].setdefault("extra", {}).update(extra_tags)
    return item


def index_row(
    row_id,
    source_id="example",
    session_id="session-1",
    language="en",
    transcript_type="human",
    text="hello world",
    video_id=None,
    duration_ms=2000,
    tags=None,
    flags=None,
    allowed_uses=None,
    audio_sha=None,
    librivox_id=None,
    dedupe_key=None,
    split="train",
):
    row = {
        "id": row_id,
        "source_id": source_id,
        "session_id": session_id,
        "split": split,
        "domain": "misc",
        "language": language,
        "transcript_type": transcript_type,
        "text": text,
        "duration_ms": duration_ms,
        "audio": {
            "path": f"audio/{row_id}.wav",
            "sha256": audio_sha or ("0" * 63 + "1"),
        },
    }
    if video_id is not None:
        row["video_id"] = video_id
    if librivox_id is not None:
        row["librivox_id"] = librivox_id
    if dedupe_key is not None:
        row["dedupe_key"] = dedupe_key
    if tags is not None:
        row["tags"] = tags
    if flags is not None:
        row["flags"] = flags
    if allowed_uses is not None:
        row["allowed_uses"] = allowed_uses
    return row


class LicensePolicyTest(unittest.TestCase):
    def test_cc_by_sa_4_is_auto_approved(self):
        source = source_spec(
            license={
                "spdx": "CC-BY-SA-4.0",
                "url": "https://creativecommons.org/licenses/by-sa/4.0/",
                "attribution": "Example SA",
            }
        )
        self.assertEqual(
            acquire_pilot.license_review_status(source), "approved"
        )

    def test_spdx_identifiers_are_normalized(self):
        self.assertEqual(
            acquire_pilot.normalize_spdx(" cc-by-sa-4.0 "), "CC-BY-SA-4.0"
        )
        self.assertEqual(acquire_pilot.normalize_spdx("mit"), "MIT")
        self.assertEqual(acquire_pilot.normalize_spdx("apache-2.0"), "Apache-2.0")

    def test_cc0_nc_and_unknown_need_review(self):
        for spdx in ("CC0-1.0", "CC-BY-NC-4.0", "OpenMDW-1.1", "NOASSERTION"):
            source = source_spec(
                license={
                    "spdx": spdx,
                    "url": "https://example.test/terms",
                    "attribution": "Example",
                },
                license_review=complete_review(status="needs_review"),
            )
            self.assertEqual(
                acquire_pilot.license_review_status(source), "needs_review", spdx
            )

    def test_component_license_needs_review(self):
        source = source_spec(
            license={
                "spdx": "CC-BY-4.0",
                "url": "https://example.test",
                "attribution": "Example",
                "components": [
                    {
                        "name": "labels",
                        "spdx": "CC-BY-4.0",
                        "url": "https://example.test/labels",
                    },
                    {
                        "name": "audio",
                        "spdx": "CC0-1.0",
                        "url": "https://example.test/audio",
                    },
                ],
            },
            license_review=complete_review(status="needs_review"),
        )
        self.assertEqual(
            acquire_pilot.license_review_status(source), "needs_review"
        )

    def test_incomplete_review_needs_review(self):
        source = source_spec(license_review={"checked": "2026-12-30"})
        self.assertEqual(
            acquire_pilot.license_review_status(source), "needs_review"
        )


class SpecValidationTest(unittest.TestCase):
    def test_real_spec_is_valid(self):
        spec = json.loads(SPEC_PATH.read_text())
        sources = acquire_bulk.validate_spec(spec)
        self.assertIn("yodas3", sources)
        self.assertIn("peoples-speech-sa", sources)
        self.assertEqual(
            sources["peoples-speech-sa"]["license"]["spdx"], "CC-BY-SA-4.0"
        )
        self.assertEqual(
            acquire_pilot.license_review_status(sources["peoples-speech-sa"]),
            "approved",
        )
        self.assertEqual(
            acquire_pilot.license_review_status(sources["fareez"]), "needs_review"
        )
        self.assertEqual(
            acquire_pilot.license_review_status(sources["yodas3"]), "approved"
        )

    def test_unknown_adapter_rejected(self):
        spec = spec_fixture(sources=[source_spec(adapter="nope")])
        with self.assertRaisesRegex(RuntimeError, "adapter"):
            acquire_bulk.validate_spec(spec)

    def test_hf_adapter_requires_pinned_revision(self):
        spec = spec_fixture(sources=[source_spec(revision="main")])
        with self.assertRaisesRegex(RuntimeError, "pinned"):
            acquire_bulk.validate_spec(spec)

    def test_license_status_must_match_policy(self):
        spec = spec_fixture(
            sources=[
                source_spec(
                    license={
                        "spdx": "CC0-1.0",
                        "url": "https://example.test",
                        "attribution": "Example",
                    },
                    license_review=complete_review(status="approved"),
                )
            ]
        )
        with self.assertRaisesRegex(RuntimeError, "status"):
            acquire_bulk.validate_spec(spec)

    def test_missing_size_cap_rejected(self):
        source = source_spec()
        del source["languages"]["en"]["cap_bytes"]
        with self.assertRaisesRegex(RuntimeError, "cap_bytes"):
            acquire_bulk.validate_spec(spec_fixture(sources=[source]))

    def test_source_must_allow_training(self):
        source = source_spec(allowed_uses=["evaluation", "tuning"])
        with self.assertRaisesRegex(RuntimeError, "training"):
            acquire_bulk.validate_spec(spec_fixture(sources=[source]))

    def test_enabled_language_needs_a_configured_source(self):
        source = source_spec()
        del source["languages"]["es"]
        with self.assertRaisesRegex(RuntimeError, "es"):
            acquire_bulk.validate_spec(spec_fixture(sources=[source]))


class DryRunTest(unittest.TestCase):
    def test_plans_capped_hours_and_bytes(self):
        report = acquire_bulk.dry_run(spec_fixture())
        self.assertEqual(report["errors"], [])
        rows = {(row["source_id"], row["language"]): row for row in report["rows"]}
        en = rows[("example", "en")]
        self.assertEqual(en["hours"], 10)
        self.assertEqual(en["bytes"], 1000)
        self.assertEqual(en["planned_hours"], 5)
        self.assertEqual(en["planned_bytes"], 500)
        self.assertEqual(en["license_status"], "approved")
        self.assertEqual(report["totals"]["approved"]["planned_hours"], 15)
        self.assertEqual(report["totals"]["approved"]["planned_bytes"], 1500)
        self.assertIn("/srv/sap-eval/test-training", report["paths"]["data_dir"])
        output_dir = "/srv/sap-eval/test-training/export"
        self.assertEqual(report["paths"]["output_dir"], output_dir)
        self.assertEqual(report["paths"]["index_dir"], f"{output_dir}/index")
        self.assertEqual(
            report["paths"]["attribution_path"], f"{output_dir}/ATTRIBUTION.md"
        )
        self.assertEqual(
            report["paths"]["export_report_path"],
            f"{output_dir}/export-report.json",
        )
        self.assertEqual(
            report["paths"]["input_index_dir"],
            "/srv/sap-eval/test-training/index",
        )
        self.assertEqual(
            report["paths"]["input_index_example"],
            "/srv/sap-eval/test-training/index/part-00000.jsonl",
        )

    def test_needs_review_is_reported_separately_and_capped_total_checked(self):
        source = source_spec(
            id="reviewed",
            license={
                "spdx": "CC0-1.0",
                "url": "https://example.test",
                "attribution": "Example CC0",
            },
            license_review=complete_review(status="needs_review"),
        )
        report = acquire_bulk.dry_run(spec_fixture(sources=[source]))
        self.assertEqual(report["totals"]["approved"]["planned_bytes"], 0)
        self.assertEqual(report["totals"]["needs_review"]["planned_bytes"], 1500)
        self.assertEqual(report["errors"], [])

        small = spec_fixture(max_disk_bytes=100)
        report = acquire_bulk.dry_run(small)
        self.assertTrue(any("max_disk_bytes" in error for error in report["errors"]))

    def test_free_space_check_when_data_dir_exists(self):
        with tempfile.TemporaryDirectory() as directory:
            usage = shutil.disk_usage(directory)
            fake = type(usage)(total=usage.total, used=usage.used, free=10)
            with mock.patch("acquire_bulk.shutil.disk_usage", return_value=fake):
                report = acquire_bulk.dry_run(spec_fixture(), data_dir=directory)
        self.assertTrue(
            any("free disk" in error for error in report["errors"]), report["errors"]
        )

    def test_markdown_render_contains_numbers_and_status(self):
        report = acquire_bulk.dry_run(spec_fixture())
        markdown = acquire_bulk.render_dry_run_markdown(report)
        self.assertIn("| source | language |", markdown)
        self.assertIn("planned hours", markdown)
        self.assertIn("approved", markdown)
        self.assertIn("1500", markdown)

    def test_real_spec_dry_run_is_under_disk_cap(self):
        spec = json.loads(SPEC_PATH.read_text())
        report = acquire_bulk.dry_run(spec)
        self.assertEqual(report["errors"], [], report["errors"])
        self.assertGreater(report["totals"]["approved"]["planned_bytes"], 0)
        self.assertLessEqual(
            report["totals"]["planned_bytes"], spec["max_disk_bytes"]
        )
        markdown = acquire_bulk.render_dry_run_markdown(report)
        self.assertIn("People's Speech", markdown)


class ExportSafeguardTest(unittest.TestCase):
    def export_sources(self):
        sources = [
            source_spec(
                id="example",
                license={
                    "spdx": "CC-BY-4.0",
                    "url": "https://creativecommons.org/licenses/by/4.0/",
                    "attribution": "Example corpus, CC BY 4.0",
                },
            ),
            source_spec(
                id="shared",
                name="Shared",
                adapter="archive",
                revision="v1",
                license={
                    "spdx": "CC-BY-SA-4.0",
                    "url": "https://creativecommons.org/licenses/by-sa/4.0/",
                    "attribution": "Shared corpus, CC BY-SA 4.0",
                },
                languages={
                    "en": {
                        "hours": 5,
                        "bytes": 500,
                        "cap_hours": 5,
                        "cap_bytes": 500,
                        "enabled": True,
                    }
                },
            ),
            source_spec(
                id="reviewed",
                name="Reviewed",
                adapter="archive",
                revision="v1",
                license={
                    "spdx": "CC0-1.0",
                    "url": "https://creativecommons.org/publicdomain/zero/1.0/",
                    "attribution": "Reviewed corpus, CC0",
                },
                license_review=complete_review(status="needs_review"),
            ),
            source_spec(
                id="youtube",
                name="YouTube source",
                adapter="archive",
                revision="v1",
                transcript_type="automatic",
                youtube_derived=True,
                license={
                    "spdx": "CC-BY-3.0",
                    "url": "https://creativecommons.org/licenses/by/3.0/",
                    "attribution": "YouTube corpus, CC BY 3.0",
                },
            ),
        ]
        return spec_fixture(
            sources=sources,
            enabled_languages=["en"],
            max_disk_bytes=10_000_000,
        )

    def test_test_golden_and_session_clips_never_export(self):
        manifest = {
            "schema": 2,
            "version": "test",
            "sources": {
                "example": {
                    "allowed_uses": [
                        "evaluation",
                        "tuning",
                        "training",
                        "speaker_identification",
                    ]
                }
            },
            "items": [
                manifest_item("dev-split", "session-mixed", "dev"),
                manifest_item("test-split", "session-mixed", "test"),
                manifest_item("golden-dev", "golden-session", "dev"),
                manifest_item("golden-item", "golden-session", "test"),
                manifest_item("clean-dev", "clean-session", "dev"),
            ],
        }
        golden = {"items": [manifest_item("golden-item", "golden-session")]}
        selected, dropped = acquire_bulk.select_training_entries(
            self.export_sources(),
            manifest=manifest,
            golden_manifest=golden,
        )
        self.assertEqual([row["id"] for row in selected], ["clean-dev"])
        reasons = {row["id"]: row["reason"] for row in dropped}
        self.assertEqual(reasons["dev-split"], "test_or_golden_session")
        self.assertEqual(reasons["test-split"], "test_or_golden_session")
        self.assertEqual(reasons["golden-dev"], "test_or_golden_session")
        self.assertEqual(reasons["golden-item"], "test_or_golden_session")

    def test_golden_session_from_index_rows_excluded(self):
        manifest = {"items": [manifest_item("golden", "gold-session", "test")]}
        rows = [
            index_row("same-session", session_id="gold-session"),
            index_row("other-session", session_id="ok-session", audio_sha="a" * 64),
        ]
        selected, dropped = acquire_bulk.select_training_entries(
            self.export_sources(),
            manifest=manifest,
            index_rows=rows,
            golden_manifest={"items": manifest["items"]},
        )
        self.assertEqual([row["id"] for row in selected], ["other-session"])
        self.assertEqual(dropped[0]["reason"], "test_or_golden_session")

    def test_blocklist_by_video_id_drops_clip(self):
        rows = [
            index_row("keep", video_id="vid-keep", audio_sha="a" * 64),
            index_row("blocked", video_id="vid-blocked", audio_sha="b" * 64),
        ]
        selected, dropped = acquire_bulk.select_training_entries(
            self.export_sources(),
            index_rows=rows,
            blocklist={"video_ids": ["vid-blocked"]},
        )
        self.assertEqual([row["id"] for row in selected], ["keep"])
        self.assertEqual(dropped[0]["id"], "blocked")
        self.assertEqual(dropped[0]["reason"], "blocked")

    def test_allowed_uses_narrowing_and_missing_uses_drop(self):
        manifest = {
            "sources": {
                "example": {
                    "allowed_uses": [
                        "evaluation",
                        "tuning",
                        "training",
                        "speaker_identification",
                    ]
                }
            },
            "items": [
                manifest_item(
                    "narrow", "s1", allowed_uses=["evaluation", "tuning"]
                ),
                manifest_item("allowed", "s2", audio_sha="2" * 64),
            ],
        }
        selected, dropped = acquire_bulk.select_training_entries(
            self.export_sources(), manifest=manifest
        )
        self.assertEqual([row["id"] for row in selected], ["allowed"])
        self.assertEqual(dropped[0]["reason"], "not_allowed_training")

    def test_manifest_item_component_license_needs_review(self):
        manifest = {
            "sources": {"example": {"allowed_uses": ["training"]}},
            "items": [
                manifest_item("approved-component", "s-ok", audio_sha="1" * 64)
                | {
                    "license": {
                        "spdx": "CC-BY-4.0",
                        "url": "https://creativecommons.org/licenses/by/4.0/",
                        "attribution": "Example",
                        "components": [
                            {
                                "spdx": "CC-BY-SA-4.0",
                                "url": "https://example.test/labels",
                            }
                        ],
                    }
                },
                manifest_item("cc0-component", "s-review", audio_sha="2" * 64)
                | {
                    "license": {
                        "spdx": "CC-BY-4.0",
                        "url": "https://creativecommons.org/licenses/by/4.0/",
                        "attribution": "Example",
                        "components": [
                            {
                                "spdx": "CC0-1.0",
                                "url": "https://example.test/audio",
                            }
                        ],
                    }
                },
            ],
        }
        selected, dropped = acquire_bulk.select_training_entries(
            self.export_sources(), manifest=manifest
        )
        self.assertEqual([row["id"] for row in selected], ["approved-component"])
        self.assertEqual(
            {(row["id"], row["reason"]) for row in dropped},
            {("cc0-component", "license_needs_review")},
        )

    def test_test_split_video_ids_forbid_shared_video_clips(self):
        manifest = {
            "sources": {"example": {"allowed_uses": ["training"]}},
            "items": [
                manifest_item(
                    "manifest-test",
                    "s-test",
                    "test",
                    video_id="v-test",
                    audio_sha="1" * 64,
                ),
                manifest_item(
                    "manifest-dev",
                    "s-manifest-dev",
                    "dev",
                    video_id="v-test",
                    audio_sha="2" * 64,
                ),
            ],
        }
        rows = [
            index_row(
                "index-test",
                session_id="s-index-test",
                split="test",
                video_id="v-index",
                audio_sha="3" * 64,
            ),
            index_row(
                "index-dev",
                session_id="s-index-dev",
                split="train",
                video_id="v-index",
                audio_sha="4" * 64,
            ),
            index_row(
                "keep",
                session_id="s-keep",
                split="train",
                video_id="v-keep",
                audio_sha="5" * 64,
            ),
        ]
        selected, dropped = acquire_bulk.select_training_entries(
            self.export_sources(), manifest=manifest, index_rows=rows
        )
        self.assertEqual([row["id"] for row in selected], ["keep"])
        reasons = {row["id"]: row["reason"] for row in dropped}
        self.assertEqual(reasons["manifest-dev"], "test_or_golden_session")
        self.assertEqual(reasons["index-dev"], "test_or_golden_session")

    def test_needs_review_license_is_dropped(self):
        rows = [
            index_row("ok", audio_sha="a" * 64),
            index_row(
                "review",
                source_id="reviewed",
                audio_sha="b" * 64,
            ),
        ]
        manifest = {
            "sources": {"example": {"allowed_uses": ["training"]}},
            "items": [
                manifest_item(
                    "manifest-cc0",
                    "s-cc0",
                    audio_sha="c" * 64,
                )
                | {
                    "license": {
                        "spdx": "CC0-1.0",
                        "url": "https://example.test",
                        "attribution": "CC0",
                    }
                }
            ],
        }
        selected, dropped = acquire_bulk.select_training_entries(
            self.export_sources(), manifest=manifest, index_rows=rows
        )
        self.assertEqual([row["id"] for row in selected], ["ok"])
        reasons = {row["id"]: row["reason"] for row in dropped}
        self.assertEqual(reasons["review"], "license_needs_review")
        self.assertEqual(reasons["manifest-cc0"], "license_needs_review")

    def test_bad_transcript_wrong_language_music_silence_filters(self):
        rows = [
            index_row("ok", audio_sha="1" * 64),
            index_row("empty-transcript", text="   ", audio_sha="2" * 64),
            index_row("wrong-language", language="de", audio_sha="3" * 64),
            index_row(
                "music",
                tags={"content_type": ["music"]},
                audio_sha="4" * 64,
            ),
            index_row("silence", duration_ms=100, audio_sha="5" * 64),
            index_row(
                "flagged-silence",
                flags=["silence"],
                audio_sha="6" * 64,
            ),
            index_row(
                "flagged-language",
                flags=["wrong_language"],
                audio_sha="7" * 64,
            ),
        ]
        selected, dropped = acquire_bulk.select_training_entries(
            self.export_sources(), index_rows=rows
        )
        self.assertEqual([row["id"] for row in selected], ["ok"])
        reasons = {row["id"]: row["reason"] for row in dropped}
        self.assertEqual(reasons["empty-transcript"], "bad_transcript")
        self.assertEqual(reasons["wrong-language"], "wrong_language")
        self.assertEqual(reasons["flagged-language"], "wrong_language")
        self.assertEqual(reasons["music"], "music")
        self.assertEqual(reasons["silence"], "silence")
        self.assertEqual(reasons["flagged-silence"], "silence")

    def test_youtube_sources_require_screening_and_drop_clinical(self):
        rows = [
            index_row(
                "unscreened",
                source_id="youtube",
                video_id="yt1",
                audio_sha="1" * 64,
            ),
            index_row(
                "clinical",
                source_id="youtube",
                video_id="yt2",
                tags={"content_type": ["clinical"]},
                audio_sha="2" * 64,
            )
            | {"youtube_screen": "passed"},
            index_row(
                "cleared",
                source_id="youtube",
                video_id="yt3",
                audio_sha="3" * 64,
            )
            | {"youtube_screen": "passed"},
            index_row(
                "audio-only",
                source_id="youtube",
                audio_sha="4" * 64,
            )
            | {"youtube_screen": "passed"},
        ]
        selected, dropped = acquire_bulk.select_training_entries(
            self.export_sources(), index_rows=rows
        )
        self.assertEqual({row["id"] for row in selected}, {"cleared"})
        reasons = {row["id"]: row["reason"] for row in dropped}
        self.assertEqual(reasons["unscreened"], "youtube_screen_required")
        self.assertEqual(reasons["clinical"], "therapy_or_medical")
        self.assertEqual(
            reasons["audio-only"], "youtube_video_id_missing"
        )

    def test_dedupe_keeps_first_surviving_row(self):
        rows = [
            index_row(
                "dup-1",
                source_id="example",
                video_id="same-video",
                audio_sha="1" * 64,
            ),
            index_row(
                "dup-2",
                source_id="shared",
                video_id="same-video",
                audio_sha="2" * 64,
            ),
            index_row(
                "libri-1",
                source_id="example",
                librivox_id="work-1",
                audio_sha="3" * 64,
            ),
            index_row(
                "libri-2",
                source_id="shared",
                librivox_id="work-1",
                audio_sha="4" * 64,
            ),
            index_row(
                "audio-1",
                source_id="example",
                audio_sha="5" * 64,
            ),
            index_row(
                "audio-2",
                source_id="shared",
                audio_sha="5" * 64,
            ),
        ]
        selected, dropped = acquire_bulk.select_training_entries(
            self.export_sources(), index_rows=rows
        )
        self.assertEqual(
            [row["id"] for row in selected], ["dup-1", "libri-1", "audio-1"]
        )
        self.assertEqual({row["reason"] for row in dropped}, {"duplicate"})
        self.assertEqual(len(dropped), 3)

    def test_transcript_type_filter(self):
        rows = [
            index_row("human", transcript_type="human", audio_sha="1" * 64),
            index_row(
                "auto", transcript_type="automatic", audio_sha="2" * 64
            ),
            index_row(
                "machine", transcript_type="machine_made", audio_sha="3" * 64
            ),
            index_row("bad", transcript_type="guessed", audio_sha="4" * 64),
        ]
        selected, dropped = acquire_bulk.select_training_entries(
            self.export_sources(),
            index_rows=rows,
            transcript_types=["human", "automatic"],
        )
        self.assertEqual({row["id"] for row in selected}, {"human", "auto"})
        reasons = {row["id"]: row["reason"] for row in dropped}
        self.assertEqual(reasons["machine"], "transcript_type_filtered")
        self.assertEqual(reasons["bad"], "invalid_transcript_type")

    def test_write_export_shards_attribution_report_and_manifest(self):
        spec = self.export_sources()
        spec["shard_max_entries"] = 1
        rows = [
            index_row("one", source_id="example", audio_sha="1" * 64),
            index_row("two", source_id="shared", audio_sha="2" * 64),
            index_row(
                "three", source_id="reviewed", audio_sha="3" * 64
            ),
        ]
        selected, dropped = acquire_bulk.select_training_entries(
            spec, index_rows=rows
        )
        with tempfile.TemporaryDirectory() as directory:
            result = acquire_bulk.write_training_export(
                directory, selected, spec, dropped
            )
            out = Path(directory)
            manifest = json.loads((out / "index-manifest.json").read_text())
            self.assertEqual(manifest["total_entries"], 2)
            self.assertEqual(len(manifest["shards"]), 2)
            for shard in manifest["shards"]:
                path = out / shard["path"]
                self.assertTrue(path.is_file())
                self.assertEqual(
                    acquire_pilot.sha256_file(path), shard["sha256"]
                )
                lines = path.read_text().strip().splitlines()
                self.assertEqual(len(lines), shard["entries"])
                row = json.loads(lines[0])
                self.assertEqual(row["schema_version"], 1)
                self.assertEqual(row["license"]["status"], "approved")
                self.assertEqual(row["allowed_uses"][2], "training")
                self.assertIn("transcript_type", row)
            attribution = (out / "ATTRIBUTION.md").read_text()
            self.assertIn("Example corpus, CC BY 4.0", attribution)
            self.assertIn("Shared corpus, CC BY-SA 4.0", attribution)
            self.assertIn("Share-alike", attribution)
            self.assertNotIn("Reviewed corpus", attribution)
            report = json.loads((out / "export-report.json").read_text())
            self.assertEqual(report["selected"], 2)
            self.assertEqual(report["dropped"]["license_needs_review"]["count"], 1)
            self.assertEqual(result["shards"], 2)

    def test_dedupe_checks_every_key_not_only_priority(self):
        rows = [
            index_row(
                "first",
                video_id="v1",
                librivox_id="l1",
                dedupe_key="key-1",
                audio_sha="1" * 64,
            ),
            index_row(
                "same-video",
                video_id="v1",
                dedupe_key="key-2",
                audio_sha="2" * 64,
            ),
            index_row(
                "same-librivox",
                video_id="v3",
                librivox_id="l1",
                dedupe_key="key-3",
                audio_sha="3" * 64,
            ),
            index_row(
                "same-audio",
                video_id="v4",
                dedupe_key="key-4",
                audio_sha="1" * 64,
            ),
        ]
        selected, dropped = acquire_bulk.select_training_entries(
            self.export_sources(), index_rows=rows
        )
        self.assertEqual([row["id"] for row in selected], ["first"])
        self.assertEqual({row["reason"] for row in dropped}, {"duplicate"})
        self.assertEqual(
            {row["id"] for row in dropped},
            {"same-video", "same-librivox", "same-audio"},
        )

    def test_test_split_without_session_id_is_dropped(self):
        manifest = {
            "sources": {"example": {"allowed_uses": ["training"]}},
            "items": [manifest_item("manifest-test-null", None, "test")],
        }
        rows = [
            index_row(
                "index-test-null",
                session_id=None,
                split="test",
                audio_sha="1" * 64,
            ),
            index_row(
                "dev-null-session",
                session_id=None,
                split="dev",
                audio_sha="2" * 64,
            ),
        ]
        selected, dropped = acquire_bulk.select_training_entries(
            self.export_sources(), manifest=manifest, index_rows=rows
        )
        self.assertEqual([row["id"] for row in selected], ["dev-null-session"])
        self.assertEqual(
            {row["id"]: row["reason"] for row in dropped},
            {
                "manifest-test-null": "test_or_golden_session",
                "index-test-null": "test_or_golden_session",
            },
        )

    def test_language_option_cannot_widen_beyond_spec_enabled_languages(self):
        spec = self.export_sources()
        with self.assertRaisesRegex(RuntimeError, "not enabled|enabled_languages"):
            acquire_bulk.select_training_entries(
                spec,
                index_rows=[index_row("row", audio_sha="1" * 64)],
                languages=["de"],
            )
        selected, dropped = acquire_bulk.select_training_entries(
            spec,
            index_rows=[index_row("row", audio_sha="1" * 64)],
            languages=["en"],
        )
        self.assertEqual([row["id"] for row in selected], ["row"])
        self.assertEqual(dropped, [])

    def test_cli_export_requires_golden_and_blocklist(self):
        with tempfile.TemporaryDirectory() as directory:
            temp = Path(directory)
            spec = self.export_sources()
            spec_path = temp / "spec.json"
            spec_path.write_text(json.dumps(spec))
            manifest = {
                "schema": 2,
                "version": "test",
                "sources": {"example": {"allowed_uses": ["training"]}},
                "items": [manifest_item("keep", "s1", "dev")],
            }
            manifest_path = temp / "manifest.json"
            manifest_path.write_text(json.dumps(manifest))
            golden_path = temp / "golden.json"
            golden_path.write_text(json.dumps({"items": []}))
            blocklist_path = temp / "blocklist.json"
            blocklist_path.write_text(json.dumps({"video_ids": []}))
            out = temp / "export"
            with self.assertRaisesRegex(RuntimeError, "golden"):
                acquire_bulk.main(
                    [
                        "--spec",
                        str(spec_path),
                        "--export",
                        "--manifest",
                        str(manifest_path),
                        "--golden",
                        str(temp / "missing-golden.json"),
                        "--blocklist",
                        str(blocklist_path),
                        "--output-dir",
                        str(out),
                    ]
                )
            with self.assertRaisesRegex(RuntimeError, "blocklist"):
                acquire_bulk.main(
                    [
                        "--spec",
                        str(spec_path),
                        "--export",
                        "--manifest",
                        str(manifest_path),
                        "--golden",
                        str(golden_path),
                        "--blocklist",
                        str(temp / "missing-blocklist.json"),
                        "--output-dir",
                        str(out),
                    ]
                )
            missing_spec = self.export_sources()
            missing_spec["blocklist_path"] = str(temp / "missing-config-blocklist.json")
            missing_spec_path = temp / "missing-spec.json"
            missing_spec_path.write_text(json.dumps(missing_spec))
            with self.assertRaisesRegex(RuntimeError, "blocklist"):
                acquire_bulk.main(
                    [
                        "--spec",
                        str(missing_spec_path),
                        "--export",
                        "--manifest",
                        str(manifest_path),
                        "--golden",
                        str(golden_path),
                        "--output-dir",
                        str(out),
                    ]
                )

    def test_cli_export_default_golden_missing_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            temp = Path(directory)
            spec = self.export_sources()
            spec_path = temp / "spec.json"
            spec_path.write_text(json.dumps(spec))
            manifest = {
                "schema": 2,
                "version": "test",
                "sources": {"example": {"allowed_uses": ["training"]}},
                "items": [manifest_item("keep", "s1", "dev")],
            }
            manifest_path = temp / "manifest.json"
            manifest_path.write_text(json.dumps(manifest))
            blocklist_path = temp / "blocklist.json"
            blocklist_path.write_text(json.dumps({"video_ids": []}))
            out = temp / "export"
            with mock.patch.object(
                acquire_bulk,
                "DEFAULT_GOLDEN_PATH",
                "missing-default-golden.json",
            ):
                with self.assertRaisesRegex(RuntimeError, "golden"):
                    acquire_bulk.main(
                        [
                            "--spec",
                            str(spec_path),
                            "--export",
                            "--manifest",
                            str(manifest_path),
                            "--blocklist",
                            str(blocklist_path),
                            "--output-dir",
                            str(out),
                        ]
                    )
            self.assertFalse(out.exists())

    def test_cli_export_rejects_input_index_inside_output_dir(self):
        with tempfile.TemporaryDirectory() as directory:
            temp = Path(directory)
            spec = self.export_sources()
            spec_path = temp / "spec.json"
            spec_path.write_text(json.dumps(spec))
            manifest = {
                "schema": 2,
                "version": "test",
                "sources": {"example": {"allowed_uses": ["training"]}},
                "items": [manifest_item("keep", "s1", "dev")],
            }
            manifest_path = temp / "manifest.json"
            manifest_path.write_text(json.dumps(manifest))
            golden_path = temp / "golden.json"
            golden_path.write_text(json.dumps({"items": []}))
            blocklist_path = temp / "blocklist.json"
            blocklist_path.write_text(json.dumps({"video_ids": []}))
            out = temp / "export"
            input_index = out / "index" / "part-00000.jsonl"
            input_index.parent.mkdir(parents=True)
            input_index.write_text(
                json.dumps(index_row("keep", audio_sha="1" * 64)) + "\n"
            )
            with self.assertRaisesRegex(RuntimeError, "input index|inside export"):
                acquire_bulk.main(
                    [
                        "--spec",
                        str(spec_path),
                        "--export",
                        "--manifest",
                        str(manifest_path),
                        "--golden",
                        str(golden_path),
                        "--input-index",
                        str(input_index),
                        "--blocklist",
                        str(blocklist_path),
                        "--output-dir",
                        str(out),
                    ]
                )
            self.assertTrue(input_index.is_file())

    def test_cli_export_defaults_golden_and_blocklist_paths(self):
        with tempfile.TemporaryDirectory() as directory:
            temp = Path(directory)
            spec = self.export_sources()
            spec_path = temp / "spec.json"
            spec_path.write_text(json.dumps(spec))
            manifest = {
                "schema": 2,
                "version": "test",
                "sources": {"example": {"allowed_uses": ["training"]}},
                "items": [manifest_item("keep", "s1", "dev")],
            }
            manifest_path = temp / "manifest.json"
            manifest_path.write_text(json.dumps(manifest))
            out = temp / "export"
            with contextlib.redirect_stdout(io.StringIO()):
                acquire_bulk.main(
                    [
                        "--spec",
                        str(spec_path),
                        "--export",
                        "--manifest",
                        str(manifest_path),
                        "--output-dir",
                        str(out),
                    ]
                )
            self.assertTrue((out / "index-manifest.json").is_file())
            report = json.loads((out / "export-report.json").read_text())
            self.assertEqual(report["selected"], 1)

    def test_empty_export_fails_before_writing(self):
        spec = self.export_sources()
        with tempfile.TemporaryDirectory() as directory:
            out = Path(directory) / "export"
            with self.assertRaisesRegex(RuntimeError, "no selected rows"):
                acquire_bulk.write_training_export(out, [], spec, [])
            self.assertFalse(out.exists())

    def test_license_components_preserve_share_alike_attribution(self):
        spec = self.export_sources()
        spec["sources"].append(
            source_spec(
                id="component-sa",
                name="Component SA source",
                adapter="archive",
                revision="v1",
                license={
                    "spdx": "CC-BY-4.0",
                    "url": "https://creativecommons.org/licenses/by/4.0/",
                    "attribution": "Component corpus, CC BY 4.0 + CC BY-SA 4.0 component",
                    "components": [
                        {
                            "name": "labels",
                            "spdx": "CC-BY-4.0",
                            "url": "https://creativecommons.org/licenses/by/4.0/",
                        },
                        {
                            "name": "adapted-audio",
                            "spdx": "CC-BY-SA-4.0",
                            "url": "https://creativecommons.org/licenses/by-sa/4.0/",
                        },
                    ],
                },
            )
        )
        rows = [
            index_row(
                "component-row",
                source_id="component-sa",
                audio_sha="9" * 64,
            )
        ]
        selected, dropped = acquire_bulk.select_training_entries(
            spec, index_rows=rows
        )
        self.assertEqual(len(selected), 1)
        with tempfile.TemporaryDirectory() as directory:
            acquire_bulk.write_training_export(directory, selected, spec, dropped)
            out = Path(directory)
            attribution = (out / "ATTRIBUTION.md").read_text()
            self.assertIn("Share-alike", attribution)
            self.assertIn("CC-BY-SA-4.0", attribution)
            row = json.loads(
                (out / "index" / "part-00000.jsonl").read_text().splitlines()[0]
            )
            component_spdx = {
                component["spdx"] for component in row["license"]["components"]
            }
            self.assertIn("CC-BY-SA-4.0", component_spdx)
            component_status = {
                component["spdx"]: component["status"]
                for component in row["license"]["components"]
            }
            self.assertEqual(component_status["CC-BY-4.0"], "approved")
            self.assertEqual(component_status["CC-BY-SA-4.0"], "approved")

    def test_reexport_removes_stale_shards_after_blocklist(self):
        spec = self.export_sources()
        spec["shard_max_entries"] = 1
        rows = [
            index_row("one", video_id="v1", audio_sha="1" * 64),
            index_row("two", video_id="v2", audio_sha="2" * 64),
        ]
        selected, dropped = acquire_bulk.select_training_entries(
            spec, index_rows=rows
        )
        with tempfile.TemporaryDirectory() as directory:
            acquire_bulk.write_training_export(directory, selected, spec, dropped)
            out = Path(directory)
            self.assertTrue((out / "index" / "part-00001.jsonl").is_file())
            selected, dropped = acquire_bulk.select_training_entries(
                spec,
                index_rows=rows,
                blocklist={"video_ids": ["v2"]},
            )
            acquire_bulk.write_training_export(directory, selected, spec, dropped)
            self.assertFalse((out / "index" / "part-00001.jsonl").exists())
            manifest = json.loads((out / "index-manifest.json").read_text())
            self.assertEqual(manifest["total_entries"], 1)
            self.assertEqual(len(manifest["shards"]), 1)

    def test_cli_dry_run_and_export(self):
        with tempfile.TemporaryDirectory() as directory:
            temp = Path(directory)
            spec = self.export_sources()
            spec_path = temp / "spec.json"
            spec_path.write_text(json.dumps(spec))
            output = io.StringIO()
            with contextlib.redirect_stdout(output):
                acquire_bulk.main(["--spec", str(spec_path), "--dry-run"])
            self.assertIn("planned hours", output.getvalue())

            manifest = {
                "schema": 2,
                "version": "test",
                "sources": {
                    "example": {
                        "allowed_uses": [
                            "evaluation",
                            "tuning",
                            "training",
                            "speaker_identification",
                        ]
                    }
                },
                "items": [
                    manifest_item("keep", "keep-session", "dev"),
                    manifest_item("test-only", "test-session", "test"),
                ],
            }
            manifest_path = temp / "manifest.json"
            manifest_path.write_text(json.dumps(manifest))
            golden_path = temp / "golden.json"
            golden_path.write_text(json.dumps({"items": []}))
            blocklist_path = temp / "blocklist.json"
            blocklist_path.write_text(json.dumps({"video_ids": []}))
            out_dir = temp / "export"
            with contextlib.redirect_stdout(io.StringIO()):
                acquire_bulk.main(
                    [
                        "--spec",
                        str(spec_path),
                        "--export",
                        "--manifest",
                        str(manifest_path),
                        "--golden",
                        str(golden_path),
                        "--blocklist",
                        str(blocklist_path),
                        "--output-dir",
                        str(out_dir),
                    ]
                )
            self.assertTrue((out_dir / "index-manifest.json").is_file())
            report = json.loads((out_dir / "export-report.json").read_text())
            self.assertEqual(report["selected"], 1)


if __name__ == "__main__":
    unittest.main()

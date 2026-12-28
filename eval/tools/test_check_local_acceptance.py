"""Tests for local acceptance checks in consensus and single-model modes."""

import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import check_local_acceptance


def criteria():
    return {
        "corpus_version": "pilot-3",
        "max_wer": {"misc/en": 0.15},
        "max_consensus_gap_to_best": 0.02,
        "required_models": ["qwen3", "parakeet", "whisper"],
    }


def corpus():
    return {
        "items": [
            {
                "id": "one",
                "domain": "misc",
                "origin": "natural",
                "reference": {
                    "kind": "human_verified",
                    "segments": [{"language": "en", "text": "hello world"}],
                },
            }
        ]
    }


def group(wer, best=None):
    value = {
        "domain": "misc",
        "language": "en",
        "wer": wer,
        "best_model": best,
    }
    return value


def single_run(model="qwen3"):
    return {
        "models": [{"name": model}],
        "systems": {
            model: {"one": {"transcript": "hello world", "error": None}},
        },
    }


def single_report(wer=0.0, model="qwen3"):
    return {
        "corpus_version": "pilot-3",
        "systems": [
            {
                "name": model,
                "groups": [group(wer)],
                "missing_items": 0,
                "unsupported_groups": [],
            }
        ],
    }


def consensus_run():
    return {
        "models": [
            {"name": "qwen3"},
            {"name": "parakeet"},
            {"name": "whisper"},
        ],
        "systems": {
            "qwen3": {"one": {"transcript": "hello world", "error": None}},
            "parakeet": {"one": {"transcript": "hello world", "error": None}},
            "whisper": {"one": {"transcript": "hello world", "error": None}},
            "consensus": {"one": {"transcript": "hello world", "error": None}},
        },
    }


def consensus_report(wer=0.0):
    comparison = {"other_system": "qwen3", "difference": 0.0}
    return {
        "corpus_version": "pilot-3",
        "systems": [
            {
                "name": "qwen3",
                "groups": [group(0.0)],
                "missing_items": 0,
                "unsupported_groups": [],
            },
            {
                "name": "parakeet",
                "groups": [group(0.0)],
                "missing_items": 0,
                "unsupported_groups": [],
            },
            {
                "name": "whisper",
                "groups": [group(0.0)],
                "missing_items": 0,
                "unsupported_groups": [],
            },
            {
                "name": "consensus",
                "groups": [group(wer, comparison)],
                "missing_items": 0,
                "unsupported_groups": [],
            },
        ],
    }


class LocalAcceptanceTest(unittest.TestCase):
    def test_single_model_run_passes_without_consensus(self):
        failures, _lines, transcripts = check_local_acceptance.check(
            criteria(), corpus(), single_run(), single_report()
        )
        self.assertEqual(failures, [])
        self.assertTrue(any("hello world" in line for line in transcripts))

    def test_external_reference_file_loads_with_data_dir(self):
        corpus = {
            "items": [
                {
                    "id": "one",
                    "domain": "misc",
                    "origin": "natural",
                    "reference": {
                        "kind": "human_verified",
                        "file": {"path": "references/one.json", "sha256": "a" * 64},
                    },
                }
            ]
        }
        with tempfile.TemporaryDirectory() as data_dir:
            references = Path(data_dir) / "references"
            references.mkdir()
            (references / "one.json").write_text(
                json.dumps(
                    {"segments": [{"language": "en", "text": "hello world"}]}
                )
            )
            failures, _lines, transcripts = check_local_acceptance.check(
                criteria(), corpus, single_run(), single_report(), data_dir=data_dir
            )
        self.assertEqual(failures, [])
        self.assertTrue(any("hello world" in line for line in transcripts))

    def test_single_model_threshold_failure_is_reported(self):
        failures, _lines, _transcripts = check_local_acceptance.check(
            criteria(), corpus(), single_run(), single_report(wer=0.5)
        )
        self.assertTrue(any("exceeds" in failure for failure in failures))

    def test_consensus_mode_still_requires_all_configured_models(self):
        run = consensus_run()
        run["models"] = [model for model in run["models"] if model["name"] != "whisper"]
        report = consensus_report()
        report["systems"] = [
            system for system in report["systems"] if system["name"] != "whisper"
        ]
        failures, _lines, _transcripts = check_local_acceptance.check(
            criteria(), corpus(), run, report
        )
        self.assertTrue(any("whisper" in failure for failure in failures))

    def test_consensus_gap_to_best_is_checked(self):
        comparison = {"other_system": "qwen3", "difference": 0.05}
        report = consensus_report()
        report["systems"][-1]["groups"] = [group(0.0, comparison)]
        failures, _lines, _transcripts = check_local_acceptance.check(
            criteria(), corpus(), consensus_run(), report
        )
        self.assertTrue(any("consensus gap" in failure for failure in failures))


if __name__ == "__main__":
    unittest.main()

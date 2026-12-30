"""Tests for aggregate baseline generation."""

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import aggregate_baseline


def report(**overrides):
    value = {
        "corpus_version": "corpus-1",
        "split": "test",
        "normalization_version": "3",
        "hardware": "NVIDIA RTX 4090 24GB, driver 550",
        "models": [
            {"name": "qwen3", "kind": "qwen_chat", "version": "Qwen3-ASR-1.7B"},
            {"name": "parakeet", "kind": "onnx_asr_source", "version": "v3"},
        ],
        "systems": [
            {"name": "consensus", "groups": []},
            {"name": "qwen3", "groups": []},
        ],
        "diarization": [],
        "rover": {
            "groups_compared": 1,
            "groups_better": 1,
            "groups_tied": 0,
            "groups_worse": 0,
            "mean_difference": -0.01,
            "beats_best_single": True,
            "recommendation": "keep_rover_default",
        },
    }
    value.update(overrides)
    return value


class AggregateBaselineTest(unittest.TestCase):
    def test_measured_baseline_keeps_versions_hardware_and_rover(self):
        baseline = aggregate_baseline.build_baseline(report(), "measured")
        self.assertEqual(baseline["schema"], 1)
        self.assertEqual(baseline["measurement_kind"], "measured")
        self.assertEqual(baseline["models"][0]["version"], "Qwen3-ASR-1.7B")
        self.assertIn("RTX 4090", baseline["hardware"])
        self.assertEqual(baseline["rover"]["recommendation"], "keep_rover_default")

    def test_missing_hardware_or_models_is_rejected(self):
        with self.assertRaisesRegex(RuntimeError, "hardware"):
            aggregate_baseline.build_baseline(report(hardware=None), "measured")
        with self.assertRaisesRegex(RuntimeError, "model versions"):
            aggregate_baseline.build_baseline(report(models=[]), "measured")

    def test_measured_baseline_rejects_synthetic_hardware(self):
        for hardware in (
            "synthetic fixture hardware",
            "none",
            "CPU",
            "mock",
            "mock RTX 4090",
            "placeholder hardware 1.0",
        ):
            with self.subTest(hardware=hardware):
                with self.assertRaises(RuntimeError):
                    aggregate_baseline.build_baseline(
                        report(hardware=hardware), "measured"
                    )

    def test_diagnostic_rover_recommendation_is_accepted(self):
        rover = report()["rover"]
        rover["tuning_eligible"] = False
        rover["recommendation"] = "diagnostic_only"
        baseline = aggregate_baseline.build_baseline(report(rover=rover), "measured")
        self.assertEqual(baseline["rover"]["recommendation"], "diagnostic_only")

    def test_synthetic_fixture_is_labelled_and_carries_note(self):
        baseline = aggregate_baseline.build_baseline(
            report(hardware="none (synthetic fixture)"), "synthetic_fixture"
        )
        self.assertEqual(baseline["measurement_kind"], "synthetic_fixture")
        self.assertIn("No model inference was run", baseline["note"])
        self.assertIn("pending", baseline["note"].lower())


    def test_keyterm_metrics_are_preserved(self):
        keyterms = [{"system": "qwen3", "language": "en"}]
        baseline = aggregate_baseline.build_baseline(
            report(keyterms=keyterms), "measured"
        )
        self.assertEqual(baseline["keyterms"], keyterms)

    def test_consensus_without_rover_summary_is_rejected(self):
        with self.assertRaisesRegex(RuntimeError, "ROVER"):
            aggregate_baseline.build_baseline(
                report(rover=None, systems=[{"name": "consensus"}]), "measured"
            )


if __name__ == "__main__":
    unittest.main()

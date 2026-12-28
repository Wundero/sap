import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("calibrate_qa_threshold.py")
sys.path.insert(0, str(SCRIPT.parent))
import calibrate_qa_threshold as calibrate  # noqa: E402


class CalibrateQaThresholdTest(unittest.TestCase):
    def write_inputs(self, directory, qa_utterances, reference="hello world"):
        corpus = {
            "schema": 2,
            "version": "test-1",
            "items": [
                {
                    "id": "item-1",
                    "split": "dev",
                    "reference": {
                        "kind": "human_verified",
                        "segments": [{"language": "en", "text": reference}],
                    },
                }
            ],
        }
        run = {
            "corpus_version": "test-1",
            "models": [],
            "systems": {
                "consensus": {
                    "item-1": {
                        "transcript": " ".join(
                            utterance["text"] for utterance in qa_utterances
                        ),
                        "chunks": [{"index": 0, "qa_utterances": qa_utterances}],
                    }
                }
            },
        }
        corpus_path = Path(directory) / "corpus.json"
        run_path = Path(directory) / "run.json"
        corpus_path.write_text(json.dumps(corpus))
        run_path.write_text(json.dumps(run))
        return corpus_path, run_path

    def run_script(self, corpus, run, *args):
        return subprocess.run(
            [
                sys.executable,
                str(SCRIPT),
                "--corpus",
                str(corpus),
                "--run",
                str(run),
                *args,
            ],
            check=True,
            capture_output=True,
            text=True,
        )

    def test_recommends_threshold_separating_errorful_utterances(self):
        with tempfile.TemporaryDirectory() as directory:
            corpus, run = self.write_inputs(
                directory,
                [
                    {"text": "hello", "agreement_score": 0.4},
                    {"text": "wrong", "agreement_score": 0.6},
                    {"text": "world", "agreement_score": 0.9},
                ],
                reference="hello world",
            )
            output = self.run_script(
                corpus, run, "--thresholds", "0.3,0.5,0.7,0.95", "--json"
            )
            report = json.loads(output.stdout)
            self.assertEqual(report["scored_utterances"], 3)
            self.assertEqual(report["recommended"]["threshold"], 0.7)
            self.assertAlmostEqual(report["recommended"]["f1"], 2 / 3, places=6)
            self.assertAlmostEqual(report["default"]["f1"], 2 / 3, places=6)

    def test_deletion_charges_preceding_hypothesis_utterance(self):
        errors = calibrate.align_errors(
            ["a", "b", "c"],
            ["a", "c"],
            [0, 1],
        )
        self.assertEqual(errors, {0: 1})

    def test_requires_qa_utterances_in_consensus_run(self):
        with tempfile.TemporaryDirectory() as directory:
            corpus, run = self.write_inputs(directory, [])
            with self.assertRaises(subprocess.CalledProcessError):
                self.run_script(corpus, run)
            data = json.loads(run.read_text())
            data["systems"]["consensus"]["item-1"]["chunks"] = [
                {"index": 0, "text": "hello world", "qa_utterances": []}
            ]
            run.write_text(json.dumps(data))
            result = subprocess.run(
                [
                    sys.executable,
                    str(SCRIPT),
                    "--corpus",
                    str(corpus),
                    "--run",
                    str(run),
                ],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("qa_utterances", result.stderr)


if __name__ == "__main__":
    unittest.main()

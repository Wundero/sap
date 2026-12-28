import unittest

from compare_diarization import compare_diarization


def report(candidate_der, baseline_der=0.10, candidate_missing=0):
    return {
        "diarization": [
            {
                "name": "sherpa-onnx",
                "missing_items": 0,
                "groups": [
                    {
                        "domain": "meetings",
                        "language": "en",
                        "items": 2,
                        "metrics": {"error_rate": baseline_der},
                    }
                ],
            },
            {
                "name": "speakrs",
                "missing_items": candidate_missing,
                "groups": [
                    {
                        "domain": "meetings",
                        "language": "en",
                        "items": 2,
                        "metrics": {"error_rate": candidate_der},
                    }
                ],
            },
        ]
    }


class CompareDiarizationTests(unittest.TestCase):
    def test_recommends_switch_when_candidate_is_not_worse(self):
        failures, lines, summary = compare_diarization(
            report(0.09), "sherpa-onnx", "speakrs"
        )
        self.assertEqual(failures, [])
        self.assertTrue(summary["switch_recommended"])
        self.assertTrue(any("OK" in line for line in lines))

    def test_fails_on_regression_and_missing_items(self):
        failures, _, summary = compare_diarization(
            report(0.12, candidate_missing=1), "sherpa-onnx", "speakrs"
        )
        self.assertEqual(summary["switch_recommended"], False)
        self.assertTrue(any("regression" in failure for failure in failures))
        self.assertTrue(any("missing item" in failure for failure in failures))

    def test_missing_system_is_a_failure(self):
        failures, _, summary = compare_diarization(report(0.12), "old", "speakrs")
        self.assertIsNone(summary)
        self.assertTrue(any("old" in failure for failure in failures))


if __name__ == "__main__":
    unittest.main()

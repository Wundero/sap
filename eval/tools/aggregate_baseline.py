#!/usr/bin/env python3
"""Aggregate an evaluation report into a committed baseline artifact.

The baseline records model versions, hardware, WER groups, diarization error
rate, speaker-attributed WER, timestamp accuracy, and the ROVER comparison.
Measured baselines require real hardware provenance; synthetic fixtures are
allowed only when explicitly labelled.
"""

import argparse
import json
from pathlib import Path

SCHEMA_VERSION = 1
MEASUREMENT_KINDS = ("measured", "synthetic_fixture")


def build_baseline(report, measurement_kind, note=None, hardware=None):
    if measurement_kind not in MEASUREMENT_KINDS:
        raise RuntimeError(
            f"unknown measurement kind {measurement_kind!r}; "
            f"expected one of {', '.join(MEASUREMENT_KINDS)}"
        )
    if report.get("corpus_version") is None:
        raise RuntimeError("report is missing corpus_version")
    models = report.get("models") or []
    if not models:
        raise RuntimeError("report is missing model versions")
    for model in models:
        if not model.get("name") or not model.get("version"):
            raise RuntimeError(f"model is missing name or version: {model!r}")
        if not model.get("kind"):
            raise RuntimeError(f"model {model.get('name')!r} is missing kind")
    resolved_hardware = hardware or report.get("hardware")
    if not resolved_hardware or not str(resolved_hardware).strip():
        raise RuntimeError(
            "baseline needs hardware provenance; pass --hardware or record it on the run"
        )
    if measurement_kind == "measured":
        lowered = str(resolved_hardware).lower()
        if "synthetic" in lowered or "fixture" in lowered or "pending" in lowered:
            raise RuntimeError(
                "measured baselines cannot claim synthetic or pending hardware"
            )
    system_names = {system.get("name") for system in report.get("systems", [])}
    rover = report.get("rover")
    if "consensus" in system_names and rover is None:
        raise RuntimeError("consensus report is missing the ROVER comparison summary")
    if rover is not None:
        recommendation = rover.get("recommendation")
        if recommendation not in ("keep_rover_default", "reconsider_rover_default"):
            raise RuntimeError(
                f"unexpected ROVER recommendation {recommendation!r}"
            )
    if measurement_kind == "synthetic_fixture" and not note:
        note = (
            "Synthetic fixture only: transcripts, timings, and diarization turns "
            "are hand-written to exercise scoring. No model inference was run "
            "and no real corpus audio was used. Real RTX 4090 baseline pending."
        )
    baseline = {
        "schema": SCHEMA_VERSION,
        "measurement_kind": measurement_kind,
        "corpus_version": report["corpus_version"],
        "split": report.get("split"),
        "normalization_version": report.get("normalization_version"),
        "hardware": resolved_hardware,
        "note": note or "",
        "models": models,
        "rover": rover,
        "systems": report.get("systems", []),
        "diarization": report.get("diarization", []),
    }
    for key in ("excluded_by_allowed_uses", "coverage_gaps"):
        if key in report:
            baseline[key] = report[key]
    return baseline


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--report", required=True)
    parser.add_argument("--output", required=True)
    parser.add_argument(
        "--measurement-kind",
        choices=MEASUREMENT_KINDS,
        default="measured",
    )
    parser.add_argument("--hardware", help="hardware description override")
    parser.add_argument("--note", help="provenance note stored with the baseline")
    args = parser.parse_args()
    report = json.loads(Path(args.report).read_text())
    baseline = build_baseline(
        report, args.measurement_kind, note=args.note, hardware=args.hardware
    )
    output = Path(args.output)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(baseline, indent=2, ensure_ascii=False) + "\n")
    print(f"wrote {output} with {len(baseline['systems'])} system(s)")


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Compare diarization error rates between two systems on the same corpus report."""

import argparse
import json
from pathlib import Path


def _group_key(group):
    return (group["domain"], group["language"])


def compare_diarization(report, baseline_name, candidate_name, max_regression=0.0):
    """Return (failures, lines, summary) comparing candidate DER against baseline."""
    failures = []
    lines = []
    systems = {system["name"]: system for system in report.get("diarization", [])}
    baseline = systems.get(baseline_name)
    candidate = systems.get(candidate_name)
    if baseline is None:
        failures.append(f"report has no diarization system {baseline_name!r}")
    if candidate is None:
        failures.append(f"report has no diarization system {candidate_name!r}")
    if failures:
        return failures, lines, None

    if baseline.get("missing_items"):
        failures.append(
            f"{baseline_name} has {baseline['missing_items']} missing item(s)"
        )
    if candidate.get("missing_items"):
        failures.append(
            f"{candidate_name} has {candidate['missing_items']} missing item(s)"
        )

    baseline_groups = {_group_key(group): group for group in baseline.get("groups", [])}
    candidate_groups = {_group_key(group): group for group in candidate.get("groups", [])}
    if not baseline_groups:
        failures.append(f"{baseline_name} has no scored groups")
    groups = []
    deltas = []
    for key in sorted(baseline_groups):
        base = baseline_groups[key]
        cand = candidate_groups.get(key)
        label = f"{key[0]}/{key[1]}"
        if cand is None:
            failures.append(f"{candidate_name} has no score for {label}")
            continue
        base_der = base["metrics"]["error_rate"]
        cand_der = cand["metrics"]["error_rate"]
        delta = cand_der - base_der
        deltas.append(delta)
        groups.append(
            {
                "domain": key[0],
                "language": key[1],
                "items": base.get("items", 0),
                "baseline_error_rate": base_der,
                "candidate_error_rate": cand_der,
                "delta": delta,
            }
        )
        status = "OK" if delta <= max_regression else "FAIL"
        lines.append(
            f"{label}: {baseline_name} DER {base_der:.2%}, "
            f"{candidate_name} DER {cand_der:.2%}, "
            f"delta {delta:+.2%} ({status})"
        )
        if delta > max_regression:
            failures.append(
                f"{label} DER regression {delta:+.2%} exceeds {max_regression:+.2%}"
            )
    for key in sorted(set(candidate_groups) - set(baseline_groups)):
        lines.append(f"{key[0]}/{key[1]}: {candidate_name} only")

    summary = {
        "baseline": baseline_name,
        "candidate": candidate_name,
        "max_regression": max_regression,
        "groups": groups,
        "mean_delta": sum(deltas) / len(deltas) if deltas else 0.0,
        "worst_delta": max(deltas) if deltas else 0.0,
        "switch_recommended": not failures,
    }
    lines.append(
        f"mean delta {summary['mean_delta']:+.2%}, "
        f"worst delta {summary['worst_delta']:+.2%}, "
        f"switch_recommended={summary['switch_recommended']}"
    )
    return failures, lines, summary


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--report", required=True)
    parser.add_argument("--baseline", default="sherpa-onnx")
    parser.add_argument("--candidate", default="speakrs")
    parser.add_argument("--max-regression", type=float, default=0.0)
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()
    report = json.loads(Path(args.report).read_text())
    failures, lines, summary = compare_diarization(
        report, args.baseline, args.candidate, args.max_regression
    )
    if args.json:
        print(json.dumps({"failures": failures, "summary": summary}, indent=2))
    else:
        for line in lines:
            print(line)
        for failure in failures:
            print(f"FAIL: {failure}")
    if failures:
        raise SystemExit(1)


if __name__ == "__main__":
    main()

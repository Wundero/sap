#!/usr/bin/env python3
"""Check a local-pipeline run against the pilot acceptance thresholds."""

import argparse
import json
from pathlib import Path


def load(path):
    return json.loads(Path(path).read_text())


def reference_segments(item, data_dir):
    reference = item["reference"]
    if "segments" in reference:
        return reference["segments"]
    file = reference.get("file")
    if not file or not data_dir:
        return None
    path = Path(data_dir) / file["path"]
    if not path.is_file():
        return None
    return load(path)["segments"]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--corpus", required=True)
    parser.add_argument("--run", required=True)
    parser.add_argument("--report", required=True)
    parser.add_argument(
        "--data-dir", help="data directory for externalized reference files"
    )
    parser.add_argument(
        "--criteria", default="eval/acceptance.json", help="acceptance JSON file"
    )
    args = parser.parse_args()

    criteria = load(args.criteria)
    corpus = load(args.corpus)
    run = load(args.run)
    report = load(args.report)
    failures = []

    if report.get("corpus_version") != criteria["corpus_version"]:
        failures.append(
            f"corpus version {report.get('corpus_version')!r} does not match "
            f"{criteria['corpus_version']!r}"
        )

    systems = {system["name"]: system for system in report["systems"]}
    run_models = {model["name"] for model in run["models"]}
    for name in criteria.get("required_models", []):
        if name not in run_models:
            failures.append(f"required model {name} was not run")
            continue
        system = systems.get(name)
        if system is None:
            failures.append(f"required model {name} has no report")
            continue
        if system["missing_items"]:
            failures.append(
                f"required model {name} has {system['missing_items']} missing item(s)"
            )
        model_groups = {
            f"{group['domain']}/{group['language']}"
            for group in system["groups"]
        }
        unsupported_groups = {
            f"{group['domain']}/{group['language']}"
            for group in system.get("unsupported_groups", [])
        }
        for group_name in criteria["max_wer"]:
            if group_name in unsupported_groups:
                continue
            if group_name not in model_groups:
                failures.append(
                    f"required model {name} has no score for {group_name}"
                )
        print(f"model {name}: {len(system['groups'])} scored group(s) OK")

    consensus = systems.get("consensus")
    if consensus is None:
        failures.append("report has no consensus system")
        consensus = {"groups": [], "missing_items": 0}

    if consensus["missing_items"]:
        failures.append(f"consensus has {consensus['missing_items']} missing item(s)")
    for item in corpus["items"]:
        if item["reference"]["kind"] != "human_verified":
            continue
        result = run["systems"].get("consensus", {}).get(item["id"])
        if not result or result.get("error") or result.get("transcript") is None:
            failures.append(f"consensus failed on {item['id']}")

    groups = {
        f"{group['domain']}/{group['language']}": group
        for group in consensus["groups"]
    }
    for name, maximum in criteria["max_wer"].items():
        group = groups.get(name)
        if group is None:
            failures.append(f"required group {name} has no score")
            continue
        if group["wer"] > maximum:
            failures.append(
                f"{name} WER {group['wer']:.2%} exceeds {maximum:.0%}"
            )
        best = group.get("best_model")
        if best is None:
            failures.append(f"{name} has no individual-model comparison")
        else:
            gap = best["difference"]
            if gap > criteria["max_consensus_gap_to_best"]:
                failures.append(
                    f"{name} consensus gap {gap:.2%} exceeds "
                    f"{criteria['max_consensus_gap_to_best']:.0%}"
                )
        print(
            f"{name}: WER {group['wer']:.2%} <= {maximum:.0%}"
            + (" OK" if group["wer"] <= maximum else " FAIL")
        )

    if failures:
        print("\nLocal acceptance FAILED:")
        for failure in failures:
            print(f"- {failure}")
        raise SystemExit(1)

    print("\nLocal acceptance passed.")
    print("Consensus transcripts for natural pilot items:")
    seen = set()
    for item in corpus["items"]:
        if item["origin"] != "natural":
            continue
        segments = reference_segments(item, args.data_dir)
        if not segments:
            print(
                f"cannot display reference for {item['id']}: "
                "externalized reference file unavailable (pass --data-dir)"
            )
            continue
        key = (item["domain"], segments[0]["language"])
        if key in seen or f"{key[0]}/{key[1]}" not in criteria["max_wer"]:
            continue
        seen.add(key)
        reference = " ".join(segment["text"] for segment in segments)
        print(f"\n[{key[0]}/{key[1]}] {item['id']}")
        print(f"reference: {reference}")
        print(f"consensus: {run['systems']['consensus'][item['id']]['transcript']}")


if __name__ == "__main__":
    main()

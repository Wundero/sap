#!/usr/bin/env python3
"""Check a local evaluation run against the pilot acceptance thresholds."""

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


def check(criteria, corpus, run, report, required_models=None, data_dir=None):
    """Return (failures, lines, transcripts) for a local run against criteria."""
    failures = []
    lines = []
    if report.get("corpus_version") != criteria["corpus_version"]:
        failures.append(
            f"corpus version {report.get('corpus_version')!r} does not match "
            f"{criteria['corpus_version']!r}"
        )

    systems = {system["name"]: system for system in report.get("systems", [])}
    run_models = {model["name"] for model in run.get("models", [])}
    consensus = systems.get("consensus")
    single_model = consensus is None
    if required_models is None or len(required_models) == 0:
        if single_model and len(run_models) == 1:
            required_models = sorted(run_models)
        else:
            required_models = criteria.get("required_models", [])

    threshold_groups = criteria["max_wer"]
    for name in required_models:
        if name not in run_models:
            failures.append(f"required model {name} was not run")
            continue
        system = systems.get(name)
        if system is None:
            failures.append(f"required model {name} has no report")
            continue
        if system.get("missing_items"):
            failures.append(
                f"required model {name} has {system['missing_items']} missing item(s)"
            )
        model_groups = {
            f"{group['domain']}/{group['language']}"
            for group in system.get("groups", [])
        }
        unsupported_groups = {
            f"{group['domain']}/{group['language']}"
            for group in system.get("unsupported_groups", [])
        }
        for group_name in threshold_groups:
            if group_name in unsupported_groups:
                continue
            if group_name not in model_groups:
                failures.append(
                    f"required model {name} has no score for {group_name}"
                )
        lines.append(f"model {name}: {len(system.get('groups', []))} scored group(s) OK")

    transcript_system = "consensus"
    if consensus is None:
        if not required_models:
            failures.append("report has no consensus system")
            transcript_system = None
        else:
            transcript_system = required_models[0]
            for name in required_models:
                system = systems.get(name)
                if system is None:
                    continue
                unsupported_groups = {
                    f"{group['domain']}/{group['language']}"
                    for group in system.get("unsupported_groups", [])
                }
                for item in corpus["items"]:
                    if item["reference"]["kind"] != "human_verified":
                        continue
                    segments = reference_segments(item, data_dir)
                    if segments:
                        languages = {
                            segment["language"] for segment in segments
                        }
                        if all(
                            f"{item['domain']}/{language}" in unsupported_groups
                            for language in languages
                        ):
                            continue
                    result = run["systems"].get(name, {}).get(item["id"])
                    if not result or result.get("error") or result.get("transcript") is None:
                        failures.append(f"{name} failed on {item['id']}")
                groups = {
                    f"{group['domain']}/{group['language']}": group
                    for group in system.get("groups", [])
                }
                for group_name, maximum in threshold_groups.items():
                    if group_name in unsupported_groups:
                        continue
                    group = groups.get(group_name)
                    if group is None:
                        failures.append(
                            f"required model {name} has no score for {group_name}"
                        )
                        continue
                    if group["wer"] > maximum:
                        failures.append(
                            f"{name} {group_name} WER {group['wer']:.2%} exceeds {maximum:.0%}"
                        )
                    lines.append(
                        f"{name} {group_name}: WER {group['wer']:.2%} <= {maximum:.0%}"
                        + (" OK" if group["wer"] <= maximum else " FAIL")
                    )
    else:
        if consensus.get("missing_items"):
            failures.append(
                f"consensus has {consensus['missing_items']} missing item(s)"
            )
        for item in corpus["items"]:
            if item["reference"]["kind"] != "human_verified":
                continue
            result = run["systems"].get("consensus", {}).get(item["id"])
            if not result or result.get("error") or result.get("transcript") is None:
                failures.append(f"consensus failed on {item['id']}")

        groups = {
            f"{group['domain']}/{group['language']}": group
            for group in consensus.get("groups", [])
        }
        for name, maximum in threshold_groups.items():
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
            lines.append(
                f"{name}: WER {group['wer']:.2%} <= {maximum:.0%}"
                + (" OK" if group["wer"] <= maximum else " FAIL")
            )

    transcripts = transcript_lines(
        criteria, corpus, run, threshold_groups, transcript_system, data_dir
    )
    return failures, lines, transcripts


def transcript_lines(
    criteria, corpus, run, threshold_groups, transcript_system, data_dir=None
):
    if transcript_system is None:
        return []
    lines = []
    seen = set()
    for item in corpus["items"]:
        if item["origin"] != "natural":
            continue
        segments = reference_segments(item, data_dir)
        if not segments:
            lines.append(
                f"cannot display reference for {item['id']}: "
                "externalized reference file unavailable (pass --data-dir)"
            )
            continue
        key = (item["domain"], segments[0]["language"])
        if key in seen or f"{key[0]}/{key[1]}" not in threshold_groups:
            continue
        seen.add(key)
        reference = " ".join(segment["text"] for segment in segments)
        transcript = (
            run.get("systems", {})
            .get(transcript_system, {})
            .get(item["id"], {})
            .get("transcript")
        )
        lines.append(f"\n[{key[0]}/{key[1]}] {item['id']}")
        lines.append(f"reference: {reference}")
        lines.append(f"{transcript_system}: {transcript}")
    return lines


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
    parser.add_argument(
        "--model",
        action="append",
        help="require this model instead of criteria required_models (repeatable)",
    )
    args = parser.parse_args()

    criteria = load(args.criteria)
    corpus = load(args.corpus)
    run = load(args.run)
    report = load(args.report)
    failures, lines, transcripts = check(
        criteria, corpus, run, report, args.model, args.data_dir
    )
    for line in lines:
        print(line)

    if failures:
        print("\nLocal acceptance FAILED:")
        for failure in failures:
            print(f"- {failure}")
        raise SystemExit(1)

    print("\nLocal acceptance passed.")
    if transcripts:
        print("Transcripts for natural pilot items:")
        for line in transcripts:
            print(line)


if __name__ == "__main__":
    main()

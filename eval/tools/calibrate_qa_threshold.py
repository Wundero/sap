#!/usr/bin/env python3
"""Calibrate the consensus QA review threshold against evaluation references.

The input run must come from `sap-asr-eval run` (or `rescore`) on a build with
per-utterance consensus scores, so consensus chunks contain `qa_utterances`.
Use `--split dev` to choose a threshold; keep `test` for reporting only.
"""

import argparse
import json
import unicodedata
from pathlib import Path

DEFAULT_GRID = [round(value / 100, 2) for value in range(5, 100, 5)]


def load(path):
    return json.loads(Path(path).read_text())


def is_apostrophe(character):
    return character in ("'", "\u2019", "\u02bc")


def collapse_dotted_initialisms(text):
    output = []
    index = 0
    while index < len(text):
        if text[index].isalpha() and index + 1 < len(text) and text[index + 1] == ".":
            cursor = index
            letters = 0
            while (
                cursor + 1 < len(text)
                and text[cursor].isalpha()
                and text[cursor + 1] == "."
            ):
                letters += 1
                cursor += 2
            if letters >= 2:
                output.extend(text[index:cursor:2])
                index = cursor
                continue
        output.append(text[index])
        index += 1
    return "".join(output)


def normalize(text, language):
    language = language.split("-")[0].split("_")[0].lower()
    composed = collapse_dotted_initialisms(
        unicodedata.normalize("NFKC", text).lower()
    )
    tokens = []
    current = []
    for character in composed:
        if language == "en":
            decomposed = unicodedata.normalize("NFD", character)
            if all(unicodedata.category(part) == "Mn" for part in decomposed):
                continue
        if character.isalnum() or (
            language != "en" and unicodedata.category(character) == "Mn"
        ):
            current.append(character)
        elif is_apostrophe(character):
            continue
        elif current:
            tokens.append("".join(current))
            current = []
    if current:
        tokens.append("".join(current))
    return tokens


def reference_tokens(item):
    segments = item["reference"]["segments"]
    languages = []
    for segment in segments:
        if segment["language"] not in languages:
            languages.append(segment["language"])
    hypothesis_language = languages[0] if len(languages) == 1 else "und"
    tokens = []
    for segment in segments:
        tokens.extend(normalize(segment["text"], segment["language"]))
    return tokens, hypothesis_language


def align_errors(reference, hypothesis, hypothesis_utt_ids):
    """Return error counts per hypothesis utterance index."""
    errors = {}
    n = len(reference)
    m = len(hypothesis)
    dp = [[0] * (m + 1) for _ in range(n + 1)]
    for i in range(n + 1):
        dp[i][0] = i
    for j in range(m + 1):
        dp[0][j] = j
    for i in range(1, n + 1):
        for j in range(1, m + 1):
            substitution = dp[i - 1][j - 1] + int(reference[i - 1] != hypothesis[j - 1])
            dp[i][j] = min(
                substitution,
                dp[i - 1][j] + 1,
                dp[i][j - 1] + 1,
            )

    def charge(utterance_index):
        if utterance_index is None:
            return
        errors[utterance_index] = errors.get(utterance_index, 0) + 1

    i, j = n, m
    while i > 0 or j > 0:
        if (
            i > 0
            and j > 0
            and dp[i][j]
            == dp[i - 1][j - 1] + int(reference[i - 1] != hypothesis[j - 1])
        ):
            if reference[i - 1] != hypothesis[j - 1]:
                charge(hypothesis_utt_ids[j - 1])
            i -= 1
            j -= 1
        elif j > 0 and (i == 0 or dp[i][j] == dp[i][j - 1] + 1):
            charge(hypothesis_utt_ids[j - 1])
            j -= 1
        else:
            if j > 0:
                charge(hypothesis_utt_ids[j - 1])
            elif hypothesis_utt_ids:
                charge(hypothesis_utt_ids[0])
            i -= 1
    return errors


def collect_samples(corpus, run, split):
    consensus = run.get("systems", {}).get("consensus")
    if consensus is None:
        raise SystemExit("run has no consensus system; rerun with multiple models")
    samples = []
    items = corpus.get("items", [])
    selected = 0
    missing_qa = 0
    for item in items:
        if split != "all" and item.get("split") != split:
            continue
        if item.get("reference", {}).get("kind") != "human_verified":
            continue
        selected += 1
        result = consensus.get(item["id"])
        if not result or result.get("transcript") is None:
            continue
        sampled_utterances = []
        for chunk in result.get("chunks", []):
            for utterance in chunk.get("qa_utterances", []):
                sampled_utterances.append(utterance)
        if not sampled_utterances:
            missing_qa += 1
            continue
        reference, hypothesis_language = reference_tokens(item)
        hypothesis = []
        hypothesis_utt_ids = []
        for utterance_index, utterance in enumerate(sampled_utterances):
            tokens = normalize(utterance.get("text", ""), hypothesis_language)
            hypothesis.extend(tokens)
            hypothesis_utt_ids.extend([utterance_index] * len(tokens))
        errors = align_errors(reference, hypothesis, hypothesis_utt_ids)
        for utterance_index, utterance in enumerate(sampled_utterances):
            score = utterance.get("agreement_score")
            if score is None:
                continue
            error_count = errors.get(utterance_index, 0)
            samples.append(
                {
                    "item_id": item["id"],
                    "utterance_index": utterance_index,
                    "agreement_score": float(score),
                    "errors": error_count,
                    "has_error": error_count > 0,
                }
            )
    if selected == 0:
        raise SystemExit(f"corpus has no human-verified items for split {split!r}")
    if not samples:
        detail = (
            f" ({missing_qa} item(s) had no qa_utterances)"
            if missing_qa
            else ""
        )
        raise SystemExit(
            "run has no scored consensus utterances; rerun sap-asr-eval on a "
            f"multi-model build that records qa_utterances{detail}"
        )
    return samples, missing_qa


def score_threshold(samples, threshold):
    flagged = [sample for sample in samples if sample["agreement_score"] < threshold]
    tp = sum(1 for sample in flagged if sample["has_error"])
    fp = sum(1 for sample in flagged if not sample["has_error"])
    fn = sum(
        1
        for sample in samples
        if sample["has_error"] and sample["agreement_score"] >= threshold
    )
    total_errors = sum(sample["errors"] for sample in samples)
    captured_errors = sum(sample["errors"] for sample in flagged)
    precision = tp / (tp + fp) if tp + fp else 0.0
    recall = tp / (tp + fn) if tp + fn else 0.0
    f1 = 2 * tp / (2 * tp + fp + fn) if tp else 0.0
    return {
        "threshold": threshold,
        "total_utterances": len(samples),
        "flagged_utterances": len(flagged),
        "flagged_rate": len(flagged) / len(samples) if samples else 0.0,
        "true_positives": tp,
        "false_positives": fp,
        "false_negatives": fn,
        "precision": precision,
        "recall": recall,
        "f1": f1,
        "error_word_capture": captured_errors / total_errors if total_errors else 0.0,
    }


def recommend(metrics):
    return max(
        metrics,
        key=lambda entry: (
            entry["f1"],
            entry["error_word_capture"],
            -entry["flagged_rate"],
            -entry["threshold"],
        ),
    )


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--corpus", required=True)
    parser.add_argument("--run", required=True)
    parser.add_argument("--split", default="dev", choices=["dev", "test", "all"])
    parser.add_argument(
        "--thresholds",
        default=",".join(str(value) for value in DEFAULT_GRID),
        help="comma-separated candidate thresholds",
    )
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()

    thresholds = [float(value) for value in args.thresholds.split(",") if value.strip()]
    if not thresholds or any(not (0.0 <= value <= 1.0) for value in thresholds):
        raise SystemExit("thresholds must be numbers in [0, 1]")
    corpus = load(args.corpus)
    run = load(args.run)
    samples, missing_qa = collect_samples(corpus, run, args.split)
    metrics = [score_threshold(samples, threshold) for threshold in thresholds]
    best = recommend(metrics)
    default = score_threshold(samples, 0.7)
    report = {
        "corpus_version": corpus.get("version"),
        "run_corpus_version": run.get("corpus_version"),
        "split": args.split,
        "scored_utterances": len(samples),
        "errorful_utterances": sum(1 for sample in samples if sample["has_error"]),
        "items_without_qa": missing_qa,
        "default": default,
        "recommended": best,
        "candidates": metrics,
    }
    if args.json:
        print(json.dumps(report, indent=2))
        return
    print(
        f"split={args.split} scored_utterances={len(samples)} "
        f"errorful_utterances={report['errorful_utterances']} items_without_qa={missing_qa}"
    )
    print("threshold\tflagged_rate\tprecision\trecall\tf1\terror_word_capture")
    for entry in metrics:
        print(
            f"{entry['threshold']:.2f}\t{entry['flagged_rate']:.3f}\t"
            f"{entry['precision']:.3f}\t{entry['recall']:.3f}\t"
            f"{entry['f1']:.3f}\t{entry['error_word_capture']:.3f}"
        )
    print(
        f"default 0.70: f1={default['f1']:.3f} flagged_rate={default['flagged_rate']:.3f}"
    )
    print(
        f"recommended threshold {best['threshold']:.2f}: "
        f"f1={best['f1']:.3f} flagged_rate={best['flagged_rate']:.3f}"
    )


if __name__ == "__main__":
    main()

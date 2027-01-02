#!/usr/bin/env python3
"""Validate bulk training-corpus specs, dry-run size plans, and export index shards."""

import argparse
import json
import math
import re
import shutil
from pathlib import Path

import acquire_pilot

TRANSCRIPT_TYPES = ("human", "automatic", "machine_made")
DEFAULT_GOLDEN_PATH = "eval/golden/golden-v1.json"
DEFAULT_BLOCKLIST_PATH = "eval/acquisition/training-blocklist.json"
HF_ADAPTERS = {"hf_shards", "hf_files", "hf_manifest", "hf_parquet"}
BULK_ADAPTERS = {
    "hf_shards",
    "hf_files",
    "hf_manifest",
    "hf_parquet",
    "http_archive",
    "openslr_opus",
    "openslr_archive",
    "figshare_archive",
    "archive",
    "fleurs",
    "ami_full",
}
ALLOWED_THERAPY_SOURCES = set(acquire_pilot.ALLOWED_THERAPY_SOURCES)
CLINICAL_DOMAINS = {"therapy", "clinical", "medical"}
DEFAULT_LICENSE_POLICY = {
    "auto_approved": list(acquire_pilot.APPROVED_LICENSES),
    "otherwise": "needs_review",
}


def _require_number(value, label, positive=True):
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise RuntimeError(f"{label} must be a number")
    if positive and value <= 0:
        raise RuntimeError(f"{label} must be positive")
    if not positive and value < 0:
        raise RuntimeError(f"{label} must not be negative")
    return value


def _validate_license_components(license_info, source_id):
    components = license_info.get("components")
    if components is None:
        return
    if not isinstance(components, list) or not components:
        raise RuntimeError(
            f"source {source_id!r} license components must be a non-empty list"
        )
    for component in components:
        if not isinstance(component, dict):
            raise RuntimeError(
                f"source {source_id!r} license component must be an object"
            )
        for field in ("spdx", "url"):
            value = component.get(field)
            if not isinstance(value, str) or not value.strip():
                raise RuntimeError(
                    f"source {source_id!r} license component needs {field}"
                )


def validate_spec(spec):
    """Validate a bulk training acquisition spec and return sources by id."""
    if not isinstance(spec, dict):
        raise RuntimeError("acquisition spec must be an object")
    for field in ("spec_version", "data_dir", "output_dir"):
        value = spec.get(field)
        if not isinstance(value, str) or not value.strip():
            raise RuntimeError(f"spec needs a non-empty {field}")
    policy = spec.get("license_policy", DEFAULT_LICENSE_POLICY)
    if not isinstance(policy, dict):
        raise RuntimeError("license_policy must be an object")
    approved = policy.get("auto_approved")
    if not isinstance(approved, list) or {
        acquire_pilot.normalize_spdx(value) for value in approved
    } != set(acquire_pilot.APPROVED_LICENSES):
        raise RuntimeError(
            "license_policy.auto_approved must match the #129 approved licences"
        )
    if policy.get("otherwise") != "needs_review":
        raise RuntimeError("license_policy.otherwise must be 'needs_review'")
    enabled_languages = spec.get("enabled_languages")
    if not isinstance(enabled_languages, list) or not enabled_languages:
        raise RuntimeError("spec needs a non-empty enabled_languages list")
    if len(set(enabled_languages)) != len(enabled_languages):
        raise RuntimeError("enabled_languages repeats a language")
    _require_number(spec.get("max_disk_bytes"), "max_disk_bytes")
    headroom = spec.get("disk_headroom_ratio", 1.0)
    _require_number(headroom, "disk_headroom_ratio")
    if headroom < 1:
        raise RuntimeError("disk_headroom_ratio must be at least 1")
    shard_max = spec.get("shard_max_entries")
    if isinstance(shard_max, bool) or not isinstance(shard_max, int) or shard_max <= 0:
        raise RuntimeError("shard_max_entries must be a positive integer")

    sources = spec.get("sources")
    if not isinstance(sources, list) or not sources:
        raise RuntimeError("acquisition spec must define a non-empty sources list")
    by_id = {}
    configured_enabled = set()
    for source in sources:
        if not isinstance(source, dict):
            raise RuntimeError("each source must be an object")
        source_id = source.get("id")
        if not isinstance(source_id, str) or not source_id.strip():
            raise RuntimeError("each source needs a non-empty id")
        if source_id in by_id:
            raise RuntimeError(f"duplicate source id {source_id!r}")
        adapter = source.get("adapter")
        if not isinstance(adapter, str) or not adapter.strip():
            raise RuntimeError(f"source {source_id!r} needs an adapter")
        if adapter not in BULK_ADAPTERS:
            raise RuntimeError(
                f"unknown adapter {adapter!r} for source {source_id!r}"
            )
        revision = source.get("revision")
        if not isinstance(revision, str) or not revision.strip():
            raise RuntimeError(f"source {source_id!r} needs a pinned revision")
        if adapter in HF_ADAPTERS and not re.fullmatch(
            r"[0-9a-f]{40}", revision.strip()
        ):
            raise RuntimeError(
                f"source {source_id!r} needs a pinned 40-hex revision for {adapter}"
            )
        acquire_pilot.license_record(source.get("license"), source_id)
        _validate_license_components(source.get("license"), source_id)
        review = source.get("license_review")
        if not isinstance(review, dict):
            raise RuntimeError(
                f"source {source_id!r} needs a recorded license_review"
            )
        for field in ("checked", "evidence", "notes"):
            value = review.get(field)
            if not isinstance(value, str) or not value.strip():
                raise RuntimeError(
                    f"source {source_id!r} license_review needs non-empty {field}"
                )
        expected_status = acquire_pilot.license_review_status(source)
        if review.get("status") != expected_status:
            raise RuntimeError(
                f"source {source_id!r} license_review status "
                f"{review.get('status')!r} does not match policy status "
                f"{expected_status!r}"
            )
        allowed = source.get("allowed_uses")
        if not isinstance(allowed, list) or not allowed:
            raise RuntimeError(f"source {source_id!r} must list allowed_uses")
        if len(set(allowed)) != len(allowed):
            raise RuntimeError(f"source {source_id!r} repeats an allowed use")
        unknown = [value for value in allowed if value not in acquire_pilot.ALLOWED_USES]
        if unknown:
            raise RuntimeError(
                f"source {source_id!r} has unknown allowed uses: {unknown}"
            )
        if "training" not in allowed:
            raise RuntimeError(
                f"source {source_id!r} allowed_uses must include training"
            )
        if source.get("transcript_type") not in TRANSCRIPT_TYPES:
            raise RuntimeError(
                f"source {source_id!r} needs transcript_type in "
                f"{list(TRANSCRIPT_TYPES)}"
            )
        languages = source.get("languages")
        if not isinstance(languages, dict) or not languages:
            raise RuntimeError(f"source {source_id!r} needs configured languages")
        for language, config in languages.items():
            if not isinstance(language, str) or not language.strip():
                raise RuntimeError(f"source {source_id!r} has an empty language")
            if not isinstance(config, dict):
                raise RuntimeError(
                    f"source {source_id!r} language {language!r} must be an object"
                )
            enabled = config.get("enabled")
            if not isinstance(enabled, bool):
                raise RuntimeError(
                    f"source {source_id!r} language {language!r} needs enabled"
                )
            if enabled:
                for field in ("hours", "bytes", "cap_hours", "cap_bytes"):
                    if field not in config:
                        raise RuntimeError(
                            f"source {source_id!r} language {language!r} "
                            f"needs {field}"
                        )
                    _require_number(
                        config[field],
                        f"source {source_id!r} language {language!r} {field}",
                    )
                configured_enabled.add(language)
            else:
                for field in ("hours", "bytes"):
                    if field in config and config[field] is not None:
                        _require_number(
                            config[field],
                            f"source {source_id!r} language {language!r} {field}",
                            positive=False,
                        )
        by_id[source_id] = source
    for language in enabled_languages:
        if language not in configured_enabled:
            raise RuntimeError(
                f"enabled language {language!r} has no enabled source row"
            )
    return by_id


def _safe_num(value):
    if isinstance(value, float) and value.is_integer():
        return int(value)
    return value


def dry_run(spec, data_dir=None):
    """Validate a spec and return a no-network size and disk plan."""
    validate_spec(spec)
    enabled_languages = list(spec["enabled_languages"])
    totals = {
        "approved": {
            "hours": 0,
            "bytes": 0,
            "planned_hours": 0,
            "planned_bytes": 0,
            "rows": 0,
        },
        "needs_review": {
            "hours": 0,
            "bytes": 0,
            "planned_hours": 0,
            "planned_bytes": 0,
            "rows": 0,
        },
    }
    rows = []
    for source in spec["sources"]:
        source_id = source["id"]
        status = source["license_review"]["status"]
        for language in enabled_languages:
            config = source["languages"].get(language)
            if config is None:
                continue
            enabled = bool(config.get("enabled"))
            hours = config.get("hours")
            size_bytes = config.get("bytes")
            row = {
                "source_id": source_id,
                "source_name": source.get("name", source_id),
                "language": language,
                "adapter": source["adapter"],
                "revision": source["revision"],
                "license_spdx": acquire_pilot.normalize_spdx(
                    source["license"]["spdx"]
                ),
                "license_url": source["license"].get("url", ""),
                "attribution": source["license"].get("attribution", ""),
                "license_status": status,
                "transcript_type": source["transcript_type"],
                "youtube_derived": bool(source.get("youtube_derived", False)),
                "enabled": enabled,
                "hours": hours,
                "bytes": size_bytes,
                "cap_hours": config.get("cap_hours"),
                "cap_bytes": config.get("cap_bytes"),
                "size_basis": config.get("size_basis", ""),
                "planned_hours": 0,
                "planned_bytes": 0,
            }
            if enabled and hours is not None and size_bytes is not None:
                plan_hours = min(hours, config["cap_hours"])
                plan_bytes = min(size_bytes, config["cap_bytes"])
                row["planned_hours"] = _safe_num(plan_hours)
                row["planned_bytes"] = int(round(plan_bytes))
                bucket = totals[status]
                bucket["hours"] += hours
                bucket["bytes"] += size_bytes
                bucket["planned_hours"] += plan_hours
                bucket["planned_bytes"] += int(round(plan_bytes))
                bucket["rows"] += 1
                totals[status]["planned_hours"] = _safe_num(
                    bucket["planned_hours"]
                )
            rows.append(row)

    planned_bytes = (
        totals["approved"]["planned_bytes"]
        + totals["needs_review"]["planned_bytes"]
    )
    planned_hours = (
        totals["approved"]["planned_hours"]
        + totals["needs_review"]["planned_hours"]
    )
    totals["planned_bytes"] = planned_bytes
    totals["planned_hours"] = _safe_num(planned_hours)
    headroom = float(spec.get("disk_headroom_ratio", 1.0))
    required_disk = int(math.ceil(planned_bytes * headroom))
    totals["required_disk_bytes"] = required_disk
    totals["free_disk_bytes"] = None
    errors = []
    max_disk = spec["max_disk_bytes"]
    if required_disk > max_disk:
        errors.append(
            f"required disk {required_disk} bytes exceeds max_disk_bytes "
            f"{max_disk}"
        )
    if data_dir is not None:
        probe = Path(data_dir)
        while not probe.exists() and probe != probe.parent:
            probe = probe.parent
        if probe.exists():
            free = shutil.disk_usage(probe).free
            totals["free_disk_bytes"] = free
            if free < required_disk:
                errors.append(
                    f"free disk {free} bytes at {probe} is less than required "
                    f"{required_disk} bytes"
                )

    data_dir_spec = spec["data_dir"].rstrip("/")
    output_dir = spec["output_dir"].rstrip("/")
    input_index_dir = spec.get("input_index_dir", f"{data_dir_spec}/index").rstrip("/")
    paths = {
        "data_dir": data_dir_spec,
        "raw_dir": f"{data_dir_spec}/raw",
        "audio_dir": f"{data_dir_spec}/audio",
        "input_index_dir": input_index_dir,
        "input_index_example": f"{input_index_dir}/part-00000.jsonl",
        "output_dir": output_dir,
        "index_dir": f"{output_dir}/index",
        "index_manifest_path": f"{output_dir}/index-manifest.json",
        "attribution_path": f"{output_dir}/ATTRIBUTION.md",
        "export_report_path": f"{output_dir}/export-report.json",
        "blocklist_path": spec.get(
            "blocklist_path", "eval/acquisition/training-blocklist.json"
        ),
    }
    return {
        "spec_version": spec["spec_version"],
        "enabled_languages": enabled_languages,
        "license_policy": spec.get("license_policy", DEFAULT_LICENSE_POLICY),
        "shard_max_entries": spec["shard_max_entries"],
        "max_disk_bytes": max_disk,
        "disk_headroom_ratio": headroom,
        "rows": rows,
        "totals": totals,
        "errors": errors,
        "paths": paths,
        "manual_steps": list(spec.get("manual_steps", [])),
    }


def _fmt_number(value):
    if value is None:
        return "—"
    if isinstance(value, float) and not value.is_integer():
        return f"{value:g}"
    return str(int(value))


def _fmt_bytes(value):
    if value is None:
        return "—"
    if value >= 1_000_000_000:
        return f"{value} ({value / 1_000_000_000:.2f} GB)"
    if value >= 1_000_000:
        return f"{value} ({value / 1_000_000:.2f} MB)"
    return str(int(value))


def render_dry_run_markdown(report):
    """Render a dry-run report as Markdown with source/language tables."""
    lines = []
    lines.append("# Bulk training acquisition dry run")
    lines.append("")
    lines.append(
        f"Generated from spec `{report['spec_version']}` without network access "
        "or downloads."
    )
    lines.append("")
    lines.append(
        "Command: `python3 eval/tools/acquire_bulk.py "
        "--spec eval/acquisition/training-v1.json --dry-run` "
        "(add `--data-dir <path>` to check free space on the target host)."
    )
    lines.append("")
    lines.append(
        "Licence policy auto-approves: "
        + ", ".join(report["license_policy"]["auto_approved"])
        + "; anything else is `needs_review`."
    )
    lines.append("")
    lines.append("## Paths")
    lines.append("")
    for key, value in report["paths"].items():
        lines.append(f"- `{key}`: `{value}`")
    lines.append("")
    lines.append("## Sources by language")
    lines.append("")
    lines.append(
        "| source | language | license | status | transcript | adapter | revision "
        "| hours | bytes | cap hours | cap bytes | planned hours | planned bytes |"
    )
    lines.append(
        "|---|---|---|---|---|---|---|---:|---:|---:|---:|---:|---:|"
    )
    for row in report["rows"]:
        if not row["enabled"]:
            continue
        lines.append(
            "| {source_id} | {language} | {license_spdx} | {license_status} | "
            "{transcript_type} | {adapter} | `{revision}` | {hours} | {bytes} | "
            "{cap_hours} | {cap_bytes} | {planned_hours} | {planned_bytes} |".format(
                source_id=row["source_id"],
                language=row["language"],
                license_spdx=row["license_spdx"],
                license_status=row["license_status"],
                transcript_type=row["transcript_type"],
                adapter=row["adapter"],
                revision=row["revision"],
                hours=_fmt_number(row["hours"]),
                bytes=_fmt_bytes(row["bytes"]),
                cap_hours=_fmt_number(row["cap_hours"]),
                cap_bytes=_fmt_bytes(row["cap_bytes"]),
                planned_hours=_fmt_number(row["planned_hours"]),
                planned_bytes=row["planned_bytes"],
            )
        )
    disabled = [row for row in report["rows"] if not row["enabled"]]
    if disabled:
        lines.append("")
        lines.append("Disabled rows:")
        lines.append("")
        for row in disabled:
            lines.append(
                f"- `{row['source_id']}` / `{row['language']}` "
                f"({_fmt_number(row['hours'])} h, {_fmt_bytes(row['bytes'])}): "
                f"{row['size_basis'] or 'size not configured'}"
            )
    lines.append("")
    lines.append("## Totals")
    lines.append("")
    for status in ("approved", "needs_review"):
        totals = report["totals"][status]
        lines.append(
            f"- {status}: {totals['rows']} row(s), "
            f"{_fmt_number(totals['planned_hours'])} planned hours, "
            f"{_fmt_bytes(totals['planned_bytes'])} planned bytes"
        )
    lines.append(
        f"- all enabled rows: {_fmt_number(report['totals']['planned_hours'])} "
        f"planned hours, {_fmt_bytes(report['totals']['planned_bytes'])} "
        f"planned bytes"
    )
    lines.append(
        f"- disk required with {report['disk_headroom_ratio']}x headroom: "
        f"{_fmt_bytes(report['totals']['required_disk_bytes'])}, "
        f"max_disk_bytes {_fmt_bytes(report['max_disk_bytes'])}"
    )
    if report["totals"].get("free_disk_bytes") is not None:
        lines.append(
            "- free disk at check path: "
            f"{_fmt_bytes(report['totals']['free_disk_bytes'])}"
        )
    else:
        lines.append(
            "- free disk check: skipped (pass `--data-dir /path` on the target "
            "host to check available space)"
        )
    lines.append("")
    if report["errors"]:
        lines.append("## Errors")
        lines.append("")
        for error in report["errors"]:
            lines.append(f"- ERROR: {error}")
        lines.append("")
    else:
        lines.append(
            f"No size-cap errors. Shards will hold at most "
            f"{report['shard_max_entries']} rows each."
        )
        lines.append("")
    lines.append("## Sources")
    lines.append("")
    seen = {}
    for row in report["rows"]:
        if row["source_id"] in seen:
            continue
        seen[row["source_id"]] = row
        lines.append(
            f"- `{row['source_id']}` ({row['source_name']}): "
            f"{row['attribution']} [{row['license_spdx']}, "
            f"{row['license_status']}]"
        )
    if report["manual_steps"]:
        lines.append("")
        lines.append("## Remaining manual/download steps")
        lines.append("")
        for step in report["manual_steps"]:
            lines.append(f"- {step}")
    lines.append("")
    return "\n".join(lines)


def _normalize_components(license_info):
    components = []
    for component in (license_info or {}).get("components") or []:
        if not isinstance(component, dict):
            continue
        spdx = acquire_pilot.normalize_spdx(component.get("spdx", ""))
        normalized = {
            "spdx": spdx,
            "url": component.get("url", ""),
            "status": acquire_pilot.license_spdx_status(component),
        }
        if component.get("name"):
            normalized["name"] = component["name"]
        if component.get("attribution"):
            normalized["attribution"] = component["attribution"]
        components.append(normalized)
    return components


def _license_record_with_components(license_info, license_status):
    license_info = license_info or {}
    return {
        "spdx": acquire_pilot.normalize_spdx(license_info.get("spdx", "")),
        "url": license_info.get("url", ""),
        "attribution": license_info.get("attribution", ""),
        "status": license_status,
        "components": _normalize_components(license_info),
    }


def _manifest_entries(manifest, spec, embedded_sources):
    entries = []
    sources = (manifest or {}).get("sources", {}) if manifest else {}
    for item in (manifest or {}).get("items", []):
        source_id = item.get("source_id")
        source_decl = sources.get(source_id) if source_id else None
        source_uses = (
            source_decl.get("allowed_uses") if isinstance(source_decl, dict) else None
        )
        item_uses = item.get("allowed_uses")
        if not isinstance(source_uses, list):
            effective_uses = None
            drop_reason = "not_allowed_training"
        elif item_uses is None:
            effective_uses = list(source_uses)
            drop_reason = None
        elif not isinstance(item_uses, list):
            effective_uses = None
            drop_reason = "not_allowed_training"
        elif any(use not in source_uses for use in item_uses):
            effective_uses = None
            drop_reason = "allowed_uses_widened"
        else:
            effective_uses = list(item_uses)
            drop_reason = None
        if effective_uses is not None and "training" not in effective_uses:
            drop_reason = "not_allowed_training"
        license_info = item.get("license") or {}
        license_status = acquire_pilot.license_spdx_status(license_info)
        reference = item.get("reference", {}) or {}
        segments = reference.get("segments") or []
        languages = {
            segment.get("language")
            for segment in segments
            if segment.get("language") is not None
        }
        language = next(iter(languages)) if len(languages) == 1 else None
        text = " ".join(
            str(segment.get("text", "")).strip()
            for segment in segments
            if str(segment.get("text", "")).strip()
        )
        if reference.get("kind") == "human_verified":
            transcript_type = "human"
        elif reference.get("kind") == "model_generated":
            transcript_type = "machine_made"
        else:
            transcript_type = None
        extra = (item.get("tags") or {}).get("extra") or {}
        content_types = []
        for key in ("content_type", "audio_type", "genre"):
            values = extra.get(key) or []
            if isinstance(values, str):
                values = [values]
            content_types.extend(str(value) for value in values)
        flags = list(extra.get("quality_flags") or []) + list(
            item.get("flags") or []
        )
        recording_source = None
        for key in ("recording_source", "audio_origin", "consent"):
            values = extra.get(key) or []
            if isinstance(values, str):
                values = [values]
            if values:
                recording_source = str(values[0])
                break
        duration_ms = item.get("duration_ms")
        if duration_ms is None and segments:
            ends = [
                segment.get("end_ms")
                for segment in segments
                if isinstance(segment.get("end_ms"), (int, float))
            ]
            starts = [
                segment.get("start_ms")
                for segment in segments
                if isinstance(segment.get("start_ms"), (int, float))
            ]
            if ends and starts:
                duration_ms = max(ends) - min(starts)
        entries.append(
            {
                "id": item.get("id"),
                "source_id": source_id,
                "source_name": (embedded_sources.get(source_id) or {}).get(
                    "name", source_id
                ),
                "session_id": item.get("session"),
                "split": item.get("split"),
                "video_id": item.get("video_id"),
                "language": language,
                "domain": item.get("domain"),
                "content_types": content_types,
                "flags": flags,
                "recording_source": recording_source,
                "transcript_type": transcript_type,
                "text": text,
                "duration_ms": duration_ms,
                "license": _license_record_with_components(
                    license_info, license_status
                ),
                "attribution": license_info.get("attribution", ""),
                "allowed_uses": effective_uses,
                "audio": item.get("audio", {}),
                "transcript": {"text": text},
                "youtube_screen": item.get("youtube_screen"),
                "librivox_id": item.get("librivox_id"),
                "dedupe_key": item.get("dedupe_key"),
                "_youtube_derived": bool(
                    (embedded_sources.get(source_id) or {}).get(
                        "youtube_derived", False
                    )
                ),
                "_drop_reason": drop_reason,
            }
        )
    return entries


def _index_entries(index_rows, sources_by_id):
    entries = []
    for row in index_rows or []:
        source_id = row.get("source_id")
        source = sources_by_id.get(source_id)
        if source is None:
            entries.append(
                {
                    "id": row.get("id"),
                    "source_id": source_id,
                    "source_name": source_id,
                    "session_id": row.get("session_id"),
                    "split": row.get("split"),
                    "video_id": row.get("video_id"),
                    "language": row.get("language"),
                    "domain": row.get("domain"),
                    "content_types": _row_content_types(row),
                    "flags": list(row.get("flags") or []),
                    "recording_source": row.get("recording_source"),
                    "transcript_type": row.get("transcript_type"),
                    "text": row.get("text", ""),
                    "duration_ms": row.get("duration_ms"),
                    "license": {
                        "spdx": "",
                        "url": "",
                        "attribution": "",
                        "status": "needs_review",
                        "components": [],
                    },
                    "attribution": "",
                    "allowed_uses": row.get("allowed_uses"),
                    "audio": row.get("audio", {}),
                    "transcript": row.get("transcript")
                    or {"text": row.get("text", "")},
                    "youtube_screen": row.get("youtube_screen"),
                    "librivox_id": row.get("librivox_id"),
                    "dedupe_key": row.get("dedupe_key"),
                    "_youtube_derived": False,
                    "_drop_reason": "unknown_source",
                }
            )
            continue
        source_uses = list(source["allowed_uses"])
        row_uses = row.get("allowed_uses")
        if row_uses is None:
            effective_uses = source_uses
            drop_reason = None
        elif not isinstance(row_uses, list):
            effective_uses = None
            drop_reason = "not_allowed_training"
        elif any(use not in source_uses for use in row_uses):
            effective_uses = None
            drop_reason = "allowed_uses_widened"
        else:
            effective_uses = list(row_uses)
            drop_reason = None
        if effective_uses is not None and "training" not in effective_uses:
            drop_reason = "not_allowed_training"
        license_info = source["license"]
        license_status = source["license_review"]["status"]
        entries.append(
            {
                "id": row.get("id"),
                "source_id": source_id,
                "source_name": source.get("name", source_id),
                "session_id": row.get("session_id"),
                "split": row.get("split"),
                "video_id": row.get("video_id"),
                "language": row.get("language"),
                "domain": row.get("domain"),
                "content_types": _row_content_types(row),
                "flags": list(row.get("flags") or []),
                "recording_source": row.get("recording_source")
                or _row_recording_source(row),
                "transcript_type": row.get("transcript_type"),
                "text": row.get("text", ""),
                "duration_ms": row.get("duration_ms"),
                "license": _license_record_with_components(
                    license_info, license_status
                ),
                "attribution": license_info.get("attribution", ""),
                "allowed_uses": effective_uses,
                "audio": row.get("audio", {}),
                "transcript": row.get("transcript")
                or {"text": row.get("text", "")},
                "youtube_screen": row.get("youtube_screen"),
                "librivox_id": row.get("librivox_id"),
                "dedupe_key": row.get("dedupe_key"),
                "_youtube_derived": bool(source.get("youtube_derived", False)),
                "_drop_reason": drop_reason,
            }
        )
    return entries


def _row_content_types(row):
    values = []
    for tag in ("content_type", "audio_type", "genre"):
        raw = (row.get("tags") or {}).get(tag)
        if isinstance(raw, str):
            raw = [raw]
        if isinstance(raw, list):
            values.extend(str(value) for value in raw)
    return values


def _row_recording_source(row):
    for key in ("recording_source", "audio_origin", "consent"):
        value = (row.get("tags") or {}).get(key)
        if isinstance(value, list) and value:
            return str(value[0])
        if isinstance(value, str) and value:
            return value
    return None


def collect_export_entries(spec, manifest=None, index_rows=None):
    """Collect normalized entries from manifest items and/or bulk index rows."""
    sources_by_id = validate_spec(spec)
    entries = _manifest_entries(manifest, spec, sources_by_id)
    entries.extend(_index_entries(index_rows, sources_by_id))
    return entries


def _forbidden_from_golden(golden_manifest):
    ids = set()
    sessions = set()
    video_ids = set()
    for item in (golden_manifest or {}).get("items", []):
        if item.get("id"):
            ids.add(item["id"])
        if item.get("session"):
            sessions.add(item["session"])
        if item.get("video_id"):
            video_ids.add(item["video_id"])
    return ids, sessions, video_ids


def _dropped_entry(entry, reason):
    return {
        "id": entry.get("id"),
        "source_id": entry.get("source_id"),
        "language": entry.get("language"),
        "reason": reason,
        "duration_ms": entry.get("duration_ms"),
    }


def _public_row(entry):
    audio = entry.get("audio") or {}
    return {
        "schema_version": 1,
        "id": entry.get("id"),
        "source_id": entry.get("source_id"),
        "session_id": entry.get("session_id"),
        "split": entry.get("split"),
        "video_id": entry.get("video_id"),
        "language": entry.get("language"),
        "domain": entry.get("domain"),
        "license": entry.get("license"),
        "attribution": entry.get("attribution"),
        "allowed_uses": entry.get("allowed_uses"),
        "transcript_type": entry.get("transcript_type"),
        "duration_ms": entry.get("duration_ms"),
        "audio": {
            "path": audio.get("path"),
            "sha256": audio.get("sha256"),
            "bytes": audio.get("bytes"),
        },
        "transcript": entry.get("transcript"),
        "librivox_id": entry.get("librivox_id"),
        "dedupe_key": entry.get("dedupe_key"),
        "youtube_screen": entry.get("youtube_screen"),
        "recording_source": entry.get("recording_source"),
    }


def select_training_entries(
    spec,
    manifest=None,
    index_rows=None,
    golden_manifest=None,
    blocklist=None,
    transcript_types=None,
    languages=None,
):
    """Apply allowed-use, leakage, quality, screening, and dedupe safeguards."""
    entries = collect_export_entries(spec, manifest, index_rows)
    golden_ids, forbidden_sessions, golden_video_ids = _forbidden_from_golden(
        golden_manifest
    )
    forbidden_video_ids = set(golden_video_ids)
    for item in (manifest or {}).get("items", []):
        if (
            item.get("split") == "test"
            or item.get("id") in golden_ids
            or item.get("session") in forbidden_sessions
            or item.get("video_id") in forbidden_video_ids
        ):
            if item.get("session"):
                forbidden_sessions.add(item["session"])
            if item.get("video_id"):
                forbidden_video_ids.add(item["video_id"])
    for row in index_rows or []:
        if (
            row.get("split") == "test"
            or row.get("id") in golden_ids
            or row.get("session_id") in forbidden_sessions
            or row.get("video_id") in forbidden_video_ids
        ):
            if row.get("session_id"):
                forbidden_sessions.add(row["session_id"])
            if row.get("video_id"):
                forbidden_video_ids.add(row["video_id"])
    # Sessions collected above can apply to rows from the other input.
    golden_sessions = {
        item.get("session")
        for item in (golden_manifest or {}).get("items", [])
        if item.get("session")
    }
    forbidden_sessions.update(golden_sessions)

    blocked_videos = set((blocklist or {}).get("video_ids", []))
    blocked_sessions = set((blocklist or {}).get("session_ids", []))
    blocked_items = set((blocklist or {}).get("item_ids", []))
    allowed_transcripts = set(transcript_types) if transcript_types else None
    enabled_languages = set(spec["enabled_languages"])
    if languages is not None:
        requested_languages = set(languages)
        disabled = sorted(requested_languages - enabled_languages)
        if disabled:
            raise RuntimeError(
                f"requested languages {disabled} are not enabled in spec "
                f"enabled_languages {sorted(enabled_languages)}"
            )
        allowed_languages = requested_languages
    else:
        allowed_languages = enabled_languages
    selected = []
    dropped = []
    seen_keys = set()

    for entry in entries:
        reason = entry.pop("_drop_reason", None)
        if (
            entry.get("split") == "test"
            or entry.get("session_id") in forbidden_sessions
            or entry.get("id") in golden_ids
            or entry.get("video_id") in forbidden_video_ids
        ):
            dropped.append(_dropped_entry(entry, "test_or_golden_session"))
            continue
        if (
            entry.get("video_id") in blocked_videos
            or entry.get("session_id") in blocked_sessions
            or entry.get("id") in blocked_items
        ):
            dropped.append(_dropped_entry(entry, "blocked"))
            continue
        if reason:
            dropped.append(_dropped_entry(entry, reason))
            continue
        if entry["license"]["status"] != "approved":
            dropped.append(_dropped_entry(entry, "license_needs_review"))
            continue
        transcript_type = entry.get("transcript_type")
        if transcript_type not in TRANSCRIPT_TYPES:
            dropped.append(_dropped_entry(entry, "invalid_transcript_type"))
            continue
        if allowed_transcripts is not None and transcript_type not in allowed_transcripts:
            dropped.append(_dropped_entry(entry, "transcript_type_filtered"))
            continue
        content_types = {value.lower() for value in entry.get("content_types", [])}
        flags = {str(value).lower() for value in entry.get("flags", [])}
        language = entry.get("language")
        if (
            not language
            or language not in allowed_languages
            or "wrong_language" in flags
            or "language_mismatch" in flags
        ):
            dropped.append(_dropped_entry(entry, "wrong_language"))
            continue
        text = str(entry.get("text") or "").strip()
        if (
            not text
            or "bad_transcript" in flags
            or "bad_transcript_quality" in flags
        ):
            dropped.append(_dropped_entry(entry, "bad_transcript"))
            continue
        if "music" in content_types or "music" in flags:
            dropped.append(_dropped_entry(entry, "music"))
            continue
        duration_ms = entry.get("duration_ms")
        if (
            "silence" in flags
            or "silence" in content_types
            or (isinstance(duration_ms, (int, float)) and duration_ms < 500)
        ):
            dropped.append(_dropped_entry(entry, "silence"))
            continue
        if entry.get("_youtube_derived"):
            if not entry.get("video_id"):
                dropped.append(_dropped_entry(entry, "youtube_video_id_missing"))
                continue
            if entry.get("youtube_screen") != "passed":
                dropped.append(_dropped_entry(entry, "youtube_screen_required"))
                continue
            clinical = (
                str(entry.get("domain") or "").lower() in CLINICAL_DOMAINS
                or bool(content_types & CLINICAL_DOMAINS)
            )
            if clinical and entry.get("recording_source") not in ALLOWED_THERAPY_SOURCES:
                dropped.append(_dropped_entry(entry, "therapy_or_medical"))
                continue
        keys = []
        if entry.get("dedupe_key"):
            keys.append(str(entry["dedupe_key"]))
        if entry.get("video_id"):
            keys.append(f"video:{entry['video_id']}")
        if entry.get("librivox_id"):
            keys.append(f"librivox:{entry['librivox_id']}")
        audio_sha = (entry.get("audio") or {}).get("sha256")
        if audio_sha:
            keys.append(f"audio:{audio_sha}")
        if any(key in seen_keys for key in keys):
            dropped.append(_dropped_entry(entry, "duplicate"))
            continue
        seen_keys.update(keys)
        entry["schema_version"] = 1
        selected.append(entry)
    return selected, dropped


def _dropped_report(dropped):
    report = {}
    for item in dropped:
        reason = item["reason"]
        bucket = report.setdefault(
            reason, {"count": 0, "sources": {}, "duration_ms": 0}
        )
        bucket["count"] += 1
        source = item.get("source_id") or "(unknown source)"
        bucket["sources"][source] = bucket["sources"].get(source, 0) + 1
        if isinstance(item.get("duration_ms"), (int, float)):
            bucket["duration_ms"] += int(item["duration_ms"])
    return report


def _license_has_share_alike(license_info):
    spdx_values = [license_info.get("spdx", "")]
    spdx_values.extend(
        component.get("spdx", "")
        for component in license_info.get("components", [])
        if isinstance(component, dict)
    )
    return any(
        acquire_pilot.normalize_spdx(spdx) == "CC-BY-SA-4.0"
        for spdx in spdx_values
    )


def write_training_export(output_dir, selected, spec, dropped):
    """Write sharded JSONL index, attribution file, report, and shard manifest."""
    if not selected:
        raise RuntimeError("training export has no selected rows; refusing to write")
    output = Path(output_dir)
    index_dir = output / "index"
    index_dir.mkdir(parents=True, exist_ok=True)
    for stale in index_dir.glob("part-*.jsonl"):
        stale.unlink()
    shard_max = int(spec["shard_max_entries"])
    shards = []
    for shard_index, offset in enumerate(range(0, len(selected), shard_max)):
        chunk = selected[offset : offset + shard_max]
        name = f"part-{shard_index:05d}.jsonl"
        path = index_dir / name
        body = "".join(
            json.dumps(_public_row(row), ensure_ascii=False, sort_keys=True)
            + "\n"
            for row in chunk
        )
        path.write_text(body)
        shards.append(
            {
                "path": f"index/{name}",
                "entries": len(chunk),
                "sha256": acquire_pilot.sha256_file(path),
            }
        )
    attribution_lines = [
        "# Training data attribution",
        "",
        "Keep this file with any model trained on the exported data.",
        "Licence status: approved under the #129 policy.",
        "",
    ]
    seen_sources = {}
    for row in selected:
        source_id = row.get("source_id")
        if source_id in seen_sources:
            continue
        seen_sources[source_id] = row
        license_info = row.get("license", {})
        attribution_lines.extend(
            [
                f"## {row.get('source_name') or source_id} (`{source_id}`)",
                "",
                f"- Attribution: {row.get('attribution') or license_info.get('attribution', '')}",
                f"- Licence: {license_info.get('spdx', '')} ({license_info.get('url', '')})",
            ]
        )
        for component in license_info.get("components", []):
            if not isinstance(component, dict):
                continue
            name = component.get("name") or "component"
            attribution_lines.append(
                f"- Component {name}: {component.get('spdx', '')} "
                f"({component.get('url', '')})"
            )
        if _license_has_share_alike(license_info):
            attribution_lines.append(
                "- Share-alike: adapted data and derivative distributions must "
                "retain CC BY-SA 4.0 and this attribution."
            )
        attribution_lines.append("")
    attribution_path = output / "ATTRIBUTION.md"
    attribution_path.write_text("\n".join(attribution_lines))
    dropped_counts = _dropped_report(dropped)
    report = {
        "spec_version": spec["spec_version"],
        "selected": len(selected),
        "shards": len(shards),
        "total_dropped": len(dropped),
        "dropped": dropped_counts,
    }
    report_path = output / "export-report.json"
    acquire_pilot.write_json_atomic(report_path, report)
    manifest = {
        "schema_version": 1,
        "spec_version": spec["spec_version"],
        "total_entries": len(selected),
        "shard_max_entries": shard_max,
        "shards": shards,
        "attribution_path": "ATTRIBUTION.md",
        "export_report_path": "export-report.json",
    }
    acquire_pilot.write_json_atomic(output / "index-manifest.json", manifest)
    return {
        "entries": len(selected),
        "shards": len(shards),
        "dropped": len(dropped),
        "index_manifest": str(output / "index-manifest.json"),
        "attribution_path": str(attribution_path),
        "export_report_path": str(report_path),
    }


def _load_json(path):
    return json.loads(Path(path).read_text())


def _load_index_rows(path):
    path = Path(path)
    files = sorted(path.glob("*.jsonl")) if path.is_dir() else [path]
    rows = []
    for file in files:
        for line in file.read_text().splitlines():
            if line.strip():
                rows.append(json.loads(line))
    return rows


def main(argv=None):
    parser = argparse.ArgumentParser()
    parser.add_argument("--spec", required=True)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--dry-run", action="store_true")
    mode.add_argument("--export", action="store_true")
    parser.add_argument("--data-dir")
    parser.add_argument("--json", action="store_true")
    parser.add_argument("--manifest")
    parser.add_argument("--golden")
    parser.add_argument("--input-index")
    parser.add_argument("--blocklist")
    parser.add_argument("--output-dir")
    parser.add_argument(
        "--transcript-type",
        action="append",
        choices=TRANSCRIPT_TYPES,
    )
    parser.add_argument("--language", action="append")
    args = parser.parse_args(argv)
    spec = _load_json(args.spec)
    if args.dry_run:
        report = dry_run(spec, data_dir=args.data_dir)
        if args.json:
            print(json.dumps(report, indent=2))
        else:
            print(render_dry_run_markdown(report), end="")
        if report["errors"]:
            raise SystemExit(1)
        return report

    validate_spec(spec)
    repo = Path(__file__).resolve().parents[2]
    if args.output_dir:
        output = Path(args.output_dir).resolve()
    else:
        default_output = spec.get("output_dir")
        if not default_output:
            parser.error("--export needs --output-dir")
        output = Path(default_output).resolve()
    try:
        output.relative_to(repo)
    except ValueError:
        pass
    else:
        raise RuntimeError(
            f"export directory {output} is inside the repository; keep audio, "
            "transcripts, and training indexes outside git"
        )
    manifest = _load_json(args.manifest) if args.manifest else None
    golden_path = (
        Path(args.golden) if args.golden else repo / DEFAULT_GOLDEN_PATH
    )
    if not golden_path.is_file():
        raise RuntimeError(
            f"golden manifest {golden_path} does not exist; pass --golden"
        )
    golden = _load_json(golden_path)
    if args.input_index:
        input_index_path = Path(args.input_index).resolve()
        try:
            input_index_path.relative_to(output)
        except ValueError:
            pass
        else:
            raise RuntimeError(
                f"input index {input_index_path} is inside export output directory "
                f"{output}; keep the acquisition index in a separate directory"
            )
    index_rows = _load_index_rows(args.input_index) if args.input_index else None
    if args.blocklist:
        blocklist_path = Path(args.blocklist)
    elif spec.get("blocklist_path"):
        blocklist_path = repo / spec["blocklist_path"]
    else:
        blocklist_path = repo / DEFAULT_BLOCKLIST_PATH
    if not blocklist_path.is_file():
        raise RuntimeError(
            f"blocklist {blocklist_path} does not exist; pass --blocklist"
        )
    blocklist = _load_json(blocklist_path)
    selected, dropped = select_training_entries(
        spec,
        manifest=manifest,
        index_rows=index_rows,
        golden_manifest=golden,
        blocklist=blocklist,
        transcript_types=args.transcript_type,
        languages=args.language,
    )
    if not selected:
        raise RuntimeError(
            f"training export selected no rows; dropped {len(dropped)} item(s)"
        )
    result = write_training_export(output, selected, spec, dropped)
    print(
        f"exported {result['entries']} item(s) in {result['shards']} shard(s); "
        f"dropped {result['dropped']} item(s); wrote {result['index_manifest']}"
    )
    return result


if __name__ == "__main__":
    main()

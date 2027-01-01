#!/usr/bin/env python3
"""Acquire an evaluation corpus from pinned, openly licensed sources."""

import argparse
import copy
import hashlib
import http.client
import io
import json
import math
import os
import re
import shutil
import struct
import subprocess
import tarfile
import tempfile
import time
import unicodedata
import urllib.error
import urllib.parse
import urllib.request
import wave
import xml.etree.ElementTree as ET
import zipfile
from pathlib import Path

USER_AGENT = "sap-asr-eval-pilot/1"

ALLOWED_USES = ("evaluation", "tuning", "training", "speaker_identification")
MAX_KEYTERMS = 128
MAX_KEYTERM_CHARS = 128
MAX_KEYTERMS_TOTAL_CHARS = 2048

# FLEURS dev/test TSV columns. Column 0 is the sentence id shared across
# languages, not a speaker id; FLEURS does not publish speaker ids.
FLEURS_COLUMNS = ("sentence_id", "filename", "text", "normalized", "words", "samples", "gender")

UNVERIFIED_LICENSES = {
    "",
    "NOASSERTION",
    "UNKNOWN",
    "unconfirmed",
    "pending",
    "proprietary",
    "Proprietary",
}

# Issue #129 policy: these licences are approved without further review. Anything
# else, including CC0 and share-alike versions other than 4.0, needs review.
APPROVED_LICENSES = (
    "CC-BY-3.0",
    "CC-BY-4.0",
    "CC-BY-SA-4.0",
    "MIT",
    "Apache-2.0",
)

_SPDX_ALIASES = {
    "CC-BY-3.0": "CC-BY-3.0",
    "CC-BY-4.0": "CC-BY-4.0",
    "CC-BY-SA-4.0": "CC-BY-SA-4.0",
    "MIT": "MIT",
    "APACHE-2.0": "Apache-2.0",
}


def normalize_spdx(value):
    """Normalize the SPDX identifiers accepted by the #129 licence policy."""
    if not isinstance(value, str):
        return ""
    return _SPDX_ALIASES.get(value.strip().upper(), value.strip())


def license_spdx_status(license_info):
    """Return ``approved`` only when the licence and all components are approved."""
    if not isinstance(license_info, dict):
        return "needs_review"
    components = [license_info]
    extra = license_info.get("components")
    if extra is not None:
        if not isinstance(extra, list):
            return "needs_review"
        components.extend(extra)
    for component in components:
        if not isinstance(component, dict):
            return "needs_review"
        spdx = component.get("spdx")
        if not isinstance(spdx, str) or normalize_spdx(spdx) not in APPROVED_LICENSES:
            return "needs_review"
    return "approved"


def license_review_status(source):
    """Return ``approved`` or ``needs_review`` from a source's licence record."""
    review = source.get("license_review")
    if not isinstance(review, dict):
        return "needs_review"
    for field in ("checked", "evidence", "notes"):
        value = review.get(field)
        if not isinstance(value, str) or not value.strip():
            return "needs_review"
    return license_spdx_status(source.get("license"))

TARGET_CATEGORIES = (
    "read_speech",
    "conversation_2",
    "conversation_3plus",
    "short",
    "medium",
    "long",
    "long_over_1h",
    "long_over_2h",
    "clean",
    "noisy",
    "distant",
    "speakerphone",
    "code_switching",
    "clinical",
)

_EXISTING_ITEMS = {}
_CHECKPOINT_PATH = None
_CHECKPOINT_VERSION = None
_CHECKPOINT_ITEMS = {}

TRANSIENT_HTTP_STATUS = {408, 425, 429, 500, 502, 503, 504}
FETCH_ATTEMPTS = 20
FETCH_BACKOFF_SECONDS = 0.5

VARIANT_PRESETS = {
    "webm_opus": {
        "format": "webm_opus",
        "extension": ".webm",
        "ffmpeg_args": ["-c:a", "libopus", "-b:a", "64k", "-f", "webm"],
    },
    "mp3": {
        "format": "mp3",
        "extension": ".mp3",
        "ffmpeg_args": ["-c:a", "libmp3lame", "-b:a", "96k", "-f", "mp3"],
    },
    "wav_48k": {
        "format": "wav",
        "extension": ".wav",
        "sample_rate_hz": 48000,
        "ffmpeg_args": ["-ar", "48000", "-ac", "1", "-c:a", "pcm_s16le"],
    },
}


# Deterministic synthetic degradations for noisy-room and speakerphone coverage.
# They reuse an openly licensed source recording and keep its human-verified
# reference text; generated audio stays under the external data directory.
TRANSFORMS = {
    "noisy": {
        "description": "synthetic pink room-noise overlay (deterministic seed)",
        "noise": "noisy",
        "derivation": "synthetic_noise",
        "extra": {"microphone": ["simulated_far_field"]},
        "ffmpeg_inputs": [
            "-f",
            "lavfi",
            "-i",
            "anoisesrc=color=pink:amplitude=0.02:seed=1",
        ],
        "ffmpeg_filter": (
            "[0:a][1:a]amix=inputs=2:duration=first:dropout_transition=0,"
            "alimiter=limit=0.95[out]"
        ),
        "map": "[out]",
    },
    "speakerphone": {
        "description": "simulated narrow-band speakerphone (band-limit and compression)",
        "noise": "speakerphone",
        "derivation": "speakerphone_simulated",
        "extra": {"microphone": ["simulated_speakerphone"]},
        "ffmpeg_filter": (
            "highpass=f=300,lowpass=f=3400,"
            "acompressor=threshold=-18dB:ratio=3:attack=5:release=80,"
            "alimiter=limit=0.95"
        ),
    },
}

ALLOWED_THERAPY_SOURCES = {
    "synthetic",
    "acted",
    "acted_mock",
    "permitted",
    "explicit_permission",
}


def resolve_transform(name):
    if name not in TRANSFORMS:
        raise RuntimeError(f"unknown audio transform {name!r}")
    return TRANSFORMS[name]


def transform_audio(source_bytes, transform_name):
    transform = resolve_transform(transform_name)
    ffmpeg = os.environ.get("FFMPEG", "ffmpeg")
    with tempfile.TemporaryDirectory() as directory:
        source_path = Path(directory) / "source.wav"
        destination = Path(directory) / "output.wav"
        source_path.write_bytes(source_bytes)
        command = [
            ffmpeg,
            "-y",
            "-loglevel",
            "error",
            "-i",
            str(source_path),
            *transform.get("ffmpeg_inputs", []),
        ]
        filter_graph = transform.get("ffmpeg_filter")
        if filter_graph:
            command.extend(["-filter_complex", filter_graph])
        if transform.get("map"):
            command.extend(["-map", transform["map"]])
        command.extend(
            ["-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le", str(destination)]
        )
        try:
            subprocess.run(command, check=True, capture_output=True, text=True)
        except FileNotFoundError as error:
            raise RuntimeError(
                "ffmpeg is required to generate derived audio; install ffmpeg "
                "or set FFMPEG to its path"
            ) from error
        except subprocess.CalledProcessError as error:
            raise RuntimeError(
                f"ffmpeg failed for transform {transform_name!r}: {error.stderr.strip()}"
            ) from error
        return destination.read_bytes()


def _is_transient_fetch_error(error):
    if isinstance(error, urllib.error.HTTPError):
        return error.code in TRANSIENT_HTTP_STATUS
    return isinstance(
        error,
        (
            urllib.error.URLError,
            TimeoutError,
            ConnectionError,
            http.client.HTTPException,
        ),
    )


def _retry_transient_fetch(operation, label):
    last_error = None
    for attempt in range(1, FETCH_ATTEMPTS + 1):
        try:
            return operation()
        except Exception as error:
            if not _is_transient_fetch_error(error):
                raise
            last_error = error
            if attempt == FETCH_ATTEMPTS:
                break
            delay = min(FETCH_BACKOFF_SECONDS * (2 ** (attempt - 1)), 8.0)
            print(
                f"transient fetch error for {label} "
                f"(attempt {attempt}/{FETCH_ATTEMPTS}): {error}; "
                f"retrying in {delay:.1f}s",
                flush=True,
            )
            time.sleep(delay)
    raise last_error


def _open_url(url):
    request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    return urllib.request.urlopen(request, timeout=120)


def fetch(url):
    return _retry_transient_fetch(lambda: _open_url(url), url)


def fetch_bytes(url):
    def download():
        with _open_url(url) as response:
            return response.read()

    return _retry_transient_fetch(download, url)


def verify_dataset_revision(dataset, revision):
    info = json.loads(fetch_bytes(f"https://huggingface.co/api/datasets/{dataset}"))
    current = info.get("sha")
    if current != revision:
        raise RuntimeError(
            f"{dataset} is at revision {current}, expected pinned {revision}; "
            "update the acquisition spec and corpus version before reacquiring"
        )


def require_pinned_audio_url(audio_url, revision):
    path = urllib.parse.urlparse(audio_url).path
    if f"/{revision}/" not in path:
        raise RuntimeError(
            f"AMI audio URL is not pinned to revision {revision}: {audio_url}"
        )


def write_manifest(manifest_path, manifest):
    manifest_path.parent.mkdir(parents=True, exist_ok=True)
    if manifest_path.exists():
        existing = json.loads(manifest_path.read_text())
        if existing == manifest:
            print(f"manifest {manifest_path} already matches")
            return
        if existing.get("version") == manifest.get("version"):
            raise RuntimeError(
                f"refusing to overwrite {manifest_path}: version "
                f"{manifest.get('version')!r} already exists with different content; "
                "bump the corpus version"
            )
        raise RuntimeError(
            f"refusing to overwrite {manifest_path}: existing version "
            f"{existing.get('version')!r} differs from {manifest.get('version')!r}"
        )
    content = json.dumps(manifest, indent=2, ensure_ascii=False) + "\n"
    temporary = manifest_path.with_name(manifest_path.name + ".tmp")
    temporary.write_text(content)
    temporary.replace(manifest_path)
    print(f"wrote {manifest_path} with {len(manifest['items'])} items")


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def sha256_file(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def item_files(item):
    files = [(item["audio"]["path"], item["audio"]["sha256"])]
    for variant in item["audio"].get("variants", {}).values():
        files.append((variant["path"], variant["sha256"]))
    reference = item.get("reference", {})
    if reference.get("file"):
        files.append((reference["file"]["path"], reference["file"]["sha256"]))
    return files


def item_asset_errors(item, data_dir):
    data_dir = Path(data_dir)
    errors = []
    for relative, expected in item_files(item):
        path = data_dir / relative
        if not path.is_file():
            errors.append(f"{item['id']}: missing {relative}")
            continue
        actual = sha256_file(path)
        if actual != expected:
            errors.append(
                f"{item['id']}: checksum mismatch for {relative}: "
                f"expected {expected}, got {actual}"
            )
    return errors


def verify_item_assets(item, data_dir):
    errors = item_asset_errors(item, data_dir)
    if errors:
        raise RuntimeError("; ".join(errors))


def verify_manifest_assets(manifest, data_dir):
    errors = []
    for item in manifest["items"]:
        errors.extend(item_asset_errors(item, data_dir))
    if errors:
        raise RuntimeError(
            "manifest asset verification failed:\n" + "\n".join(errors)
        )
    return len(manifest["items"])


def set_existing_manifest(manifest):
    global _EXISTING_ITEMS
    _EXISTING_ITEMS = {
        item["id"]: item for item in (manifest or {}).get("items", [])
    }


def set_checkpoint(path, version, existing_manifest=None):
    global _CHECKPOINT_PATH, _CHECKPOINT_VERSION, _CHECKPOINT_ITEMS
    if path is None:
        _CHECKPOINT_PATH = None
        _CHECKPOINT_VERSION = None
        _CHECKPOINT_ITEMS = {}
        return
    _CHECKPOINT_PATH = Path(path)
    _CHECKPOINT_VERSION = version
    _CHECKPOINT_ITEMS = {
        item["id"]: copy.deepcopy(item)
        for item in (existing_manifest or {}).get("items", [])
    }


def record_checkpoint_item(item):
    if _CHECKPOINT_PATH is None:
        return
    _CHECKPOINT_ITEMS[item["id"]] = copy.deepcopy(item)
    write_json_atomic(
        _CHECKPOINT_PATH,
        {
            "schema": 2,
            "version": _CHECKPOINT_VERSION,
            "items": list(_CHECKPOINT_ITEMS.values()),
        },
    )


def cached_item(item_id, data_dir, source_id=None, description_parts=()):
    item = _EXISTING_ITEMS.get(item_id)
    if item is None:
        return None
    if source_id is not None and item.get("source_id") != source_id:
        return None
    description = item.get("source", {}).get("description", "")
    if any(part not in description for part in description_parts):
        return None
    if item_asset_errors(item, data_dir):
        return None
    return copy.deepcopy(item)


def duration_seconds(rate, channels, width, pcm):
    if not rate or not channels or not width:
        return 0.0
    return len(pcm) / (rate * channels * width)


def length_label(seconds):
    if seconds >= 3600:
        return "long"
    if seconds >= 600:
        return "medium"
    return "short"


def license_record(license_info, source_id):
    if not isinstance(license_info, dict):
        raise RuntimeError(f"source {source_id!r} needs a license record")
    for field in ("spdx", "url", "attribution"):
        value = license_info.get(field)
        if not isinstance(value, str) or not value.strip():
            raise RuntimeError(
                f"source {source_id!r} license needs a non-empty {field}"
            )
    if license_info["spdx"].strip() in UNVERIFIED_LICENSES:
        raise RuntimeError(
            f"source {source_id!r} has unverified license "
            f"{license_info['spdx']!r}"
        )
    return {
        "spdx": license_info["spdx"],
        "url": license_info["url"],
        "attribution": license_info["attribution"],
    }


def validate_license_review(source):
    review = source.get("license_review")
    if not isinstance(review, dict):
        raise RuntimeError(
            f"source {source['id']!r} needs a recorded license_review"
        )
    for field in ("checked", "evidence", "notes"):
        value = review.get(field)
        if not isinstance(value, str) or not value.strip():
            raise RuntimeError(
                f"source {source['id']!r} license_review needs non-empty {field}"
            )


def require_data_dir_outside_repo(data_dir, repo):
    data_dir = Path(data_dir).resolve()
    repo = Path(repo).resolve()
    try:
        data_dir.relative_to(repo)
    except ValueError:
        return
    raise RuntimeError(
        f"data directory {data_dir} is inside the repository; keep audio and "
        "fetched references outside git, for example under /srv/sap-eval"
    )


def decode_wav(data):
    if data[:4] != b"RIFF" or data[8:12] != b"WAVE":
        raise RuntimeError("not a RIFF/WAVE file")
    position = 12
    fmt = None
    pcm = None
    while position + 8 <= len(data):
        chunk_id = data[position : position + 4]
        size = struct.unpack_from("<I", data, position + 4)[0]
        payload = data[position + 8 : position + 8 + size]
        position += 8 + size + (size & 1)
        if chunk_id == b"fmt ":
            tag, channels, rate, _, _, bits = struct.unpack_from(
                "<HHIIHH", payload
            )
            fmt = (tag, channels, rate, bits)
        elif chunk_id == b"data":
            pcm = payload
            break
    if fmt is None or pcm is None:
        raise RuntimeError("WAV is missing format or data")
    tag, channels, rate, bits = fmt
    if tag == 1 and bits == 16:
        return channels, rate, pcm
    if tag == 3 and bits == 32:
        samples = struct.unpack(f"<{len(pcm) // 4}f", pcm)
        converted = [
            max(-32768, min(32767, int(round(sample * 32767))))
            for sample in samples
        ]
        return channels, rate, struct.pack(f"<{len(converted)}h", *converted)
    raise RuntimeError(f"unsupported WAV format tag={tag} bits={bits}")


def encode_pcm16_wav(channels, rate, pcm):
    buffer = io.BytesIO()
    with wave.open(buffer, "wb") as wav:
        wav.setnchannels(channels)
        wav.setsampwidth(2)
        wav.setframerate(rate)
        wav.writeframes(pcm)
    return buffer.getvalue()


def transcode_to_pcm16(audio):
    channels, rate, pcm = decode_wav(audio)
    if channels != 1:
        raise RuntimeError(f"expected mono audio, got {channels} channels")
    return channels, rate, pcm, encode_pcm16_wav(channels, rate, pcm)


def resolve_variant(spec):
    if isinstance(spec, str):
        if spec not in VARIANT_PRESETS:
            raise RuntimeError(f"unknown audio variant {spec!r}")
        preset = VARIANT_PRESETS[spec]
        return {"name": spec, **preset}
    if not isinstance(spec, dict) or not spec.get("name"):
        raise RuntimeError(f"audio variant needs a name: {spec!r}")
    name = spec["name"]
    variant = dict(VARIANT_PRESETS.get(name, {}))
    variant.update(spec)
    if "extension" not in variant:
        raise RuntimeError(f"audio variant {name!r} needs an extension")
    if not str(variant["extension"]).startswith("."):
        variant["extension"] = "." + str(variant["extension"])
    if "ffmpeg_args" not in variant:
        raise RuntimeError(f"audio variant {name!r} needs ffmpeg_args")
    variant.setdefault("format", name)
    return variant


def variant_destination(primary_path, variant_name, extension):
    candidate = primary_path.with_suffix(extension)
    if candidate == primary_path:
        candidate = primary_path.with_name(
            f"{primary_path.stem}.{variant_name}{extension}"
        )
    return candidate


def generate_variant(source_path, destination_path, variant):
    ffmpeg = os.environ.get("FFMPEG", "ffmpeg")
    destination_path.parent.mkdir(parents=True, exist_ok=True)
    command = [
        ffmpeg,
        "-y",
        "-loglevel",
        "error",
        "-i",
        str(source_path),
        *variant["ffmpeg_args"],
        str(destination_path),
    ]
    try:
        subprocess.run(command, check=True, capture_output=True, text=True)
    except FileNotFoundError as error:
        raise RuntimeError(
            "ffmpeg is required to generate audio variants; install ffmpeg "
            "or set FFMPEG to its path"
        ) from error
    except subprocess.CalledProcessError as error:
        raise RuntimeError(
            f"ffmpeg failed for variant {variant['name']!r}: {error.stderr.strip()}"
        ) from error


def generate_variants(data_dir, primary_path, variants_spec):
    variants = {}
    for spec in variants_spec:
        variant = resolve_variant(spec)
        destination = variant_destination(
            primary_path, variant["name"], variant["extension"]
        )
        generate_variant(primary_path, destination, variant)
        entry = {
            "path": destination.relative_to(data_dir).as_posix(),
            "sha256": sha256(destination.read_bytes()),
        }
        if variant.get("format"):
            entry["format"] = variant["format"]
        if variant.get("sample_rate_hz"):
            entry["sample_rate_hz"] = int(variant["sample_rate_hz"])
        variants[variant["name"]] = entry
    return variants


def write_reference_file(data_dir, item_id, segments, url_template=None):
    if not segments:
        raise RuntimeError(f"item {item_id!r} has no reference segments to externalize")
    relative = f"references/{item_id}.json"
    path = data_dir / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    content = (
        json.dumps({"segments": segments}, indent=2, ensure_ascii=False) + "\n"
    ).encode("utf-8")
    path.write_bytes(content)
    entry = {"path": relative, "sha256": sha256(content)}
    if url_template:
        entry["url"] = url_template.format(id=item_id)
    return entry


def merge_tags(*tag_sets):
    merged = {}
    for tags in tag_sets:
        if not tags:
            continue
        for key, value in tags.items():
            if key == "extra" and isinstance(value, dict):
                merged.setdefault("extra", {}).update(value)
            else:
                merged[key] = value
    return merged


def write_item(
    data_dir,
    audio_bytes,
    item,
    variants=(),
    reference_external=False,
    reference_url=None,
):
    audio_path = data_dir / item["audio"]["path"]
    audio_path.parent.mkdir(parents=True, exist_ok=True)
    audio_path.write_bytes(audio_bytes)

    audio = {
        "path": item["audio"]["path"],
        "sha256": sha256(audio_bytes),
    }
    generated = generate_variants(data_dir, audio_path, variants)
    if generated:
        audio["variants"] = generated

    reference = item["reference"]
    if reference_external:
        reference = {
            "kind": reference["kind"],
            "file": write_reference_file(
                data_dir, item["id"], reference["segments"], reference_url
            ),
        }

    result = {
        "id": item["id"],
        "domain": item["domain"],
        "session": item["session"],
        "split": item["split"],
        "access": item.get("access", "public"),
        "origin": item.get("origin", "natural"),
    }
    if item.get("source_id") is not None:
        result["source_id"] = item["source_id"]
    if item.get("allowed_uses") is not None:
        result["allowed_uses"] = item["allowed_uses"]
    if item.get("speaker_count") is not None:
        result["speaker_count"] = item["speaker_count"]
    if item.get("tags"):
        result["tags"] = item["tags"]
    result["audio"] = audio
    result["source"] = item["source"]
    result["license"] = {
        "spdx": item["license"]["spdx"],
        "url": item["license"]["url"],
        "attribution": item["license"]["attribution"],
    }
    result["reference"] = reference
    if item.get("keyterms") is not None:
        result["keyterms"] = item["keyterms"]
    record_checkpoint_item(result)
    return result


def reference_segments(item, data_dir):
    reference = item["reference"]
    if reference.get("segments"):
        return reference["segments"]
    file_spec = reference.get("file")
    if file_spec:
        content = json.loads((data_dir / file_spec["path"]).read_text())
        return content["segments"]
    return []


def parse_fleurs_tsv(content):
    rows = []
    for line in content.decode("utf-8").splitlines():
        columns = line.split("\t")
        if len(columns) < 3:
            continue
        row = dict(zip(FLEURS_COLUMNS, columns))
        if not row["filename"].strip() or not row["text"].strip():
            continue
        rows.append(
            {
                "sentence_id": row["sentence_id"].strip(),
                "filename": Path(row["filename"].strip()).name,
                "text": row["text"].strip(),
                "gender": row.get("gender", "").strip().lower(),
            }
        )
    return rows


def select_fleurs_rows(rows, count, offset=0):
    """Pick distinct sentence prompts deterministically in TSV order.

    Column 0 is the parallel sentence id, not a speaker id. Selecting one clip
    per sentence avoids near-duplicate references; speaker identity is not
    available from FLEURS metadata. `offset` skips earlier distinct sentences so
    a dedicated item (for example a composed code-switching clip) can use a
    different recording than the general read-speech items.
    """
    selected = []
    seen = set()
    skipped = 0
    for row in rows:
        if row["sentence_id"] in seen:
            continue
        seen.add(row["sentence_id"])
        if skipped < offset:
            skipped += 1
            continue
        selected.append(row)
        if len(selected) == count:
            break
    return selected


def build_fleurs_item(source, config, item_id, row, filename, license_info):
    revision = config["revision"]
    session = f"fleurs-{config['language']}-{Path(filename).stem}"
    extra = {"speech": ["read"]}
    if row.get("gender"):
        extra["gender"] = [row["gender"]]
    tags = merge_tags(source.get("tags"), config.get("tags"))
    tags["extra"] = {**tags.get("extra", {}), **extra}
    description = (
        f"google/fleurs {config['config']} {config['split']} "
        f"archive member {filename}; sentence id {row['sentence_id']}; "
        f"gender {row.get('gender') or 'unknown'}; transcoded to mono PCM16; "
        f"revision {revision}; FLEURS publishes no speaker IDs so the session "
        "is this recording"
    )
    item = {
        "id": item_id,
        "domain": config.get("domain", "misc"),
        "session": session,
        "split": config.get("corpus_split", "test"),
        "source_id": source["id"],
        "speaker_count": 1,
        "tags": tags,
        "audio": {"path": f"audio/{item_id}.wav"},
        "source": {
            "description": description,
            "url": source.get("url", "https://huggingface.co/datasets/google/fleurs"),
        },
        "license": license_info,
        "reference": {
            "kind": "human_verified",
            "segments": [{"language": config["language"], "text": row["text"]}],
        },
    }
    if config.get("allowed_uses") is not None:
        item["allowed_uses"] = config["allowed_uses"]
    return item


def acquire_fleurs(source, data_dir):
    items = []
    data_dir = Path(data_dir)
    license_info = license_record(source.get("license"), source["id"])
    for config in source["items"]:
        base = f"data/{config['config']}"
        revision = config["revision"]
        language = config["language"]
        wanted = config["count"]
        prefix = config.get("id_prefix", f"fleurs-{language}")
        corpus_split = config.get("corpus_split", "test")
        description_parts = (
            f"google/fleurs {config['config']} {config['split']} archive member",
            f"revision {revision}",
        )
        item_ids = [f"{prefix}-{index:02}" for index in range(1, wanted + 1)]
        reusable = {
            item_id: cached_item(
                item_id,
                data_dir,
                source_id=source["id"],
                description_parts=description_parts,
            )
            for item_id in item_ids
        }
        if all(reusable.values()):
            items.extend(reusable[item_id] for item_id in item_ids)
            continue

        tsv_url = (
            f"https://huggingface.co/datasets/google/fleurs/resolve/"
            f"{revision}/{base}/{config['split']}.tsv"
        )
        archive_url = (
            f"https://huggingface.co/datasets/google/fleurs/resolve/"
            f"{revision}/{base}/audio/{config['split']}.tar.gz"
        )
        selected = select_fleurs_rows(
            parse_fleurs_tsv(fetch_bytes(tsv_url)),
            wanted,
            offset=int(config.get("offset", 0)),
        )
        if len(selected) < wanted:
            raise RuntimeError(
                f"found {len(selected)} distinct {language} sentences, need {wanted}"
            )
        needed = {}
        results = [None] * wanted
        for index, row in enumerate(selected):
            item_id = item_ids[index]
            if reusable[item_id] is not None:
                results[index] = reusable[item_id]
            else:
                needed[row["filename"]] = (index, row)

        if needed:
            with fetch(archive_url) as response:
                with tarfile.open(fileobj=response, mode="r|gz") as archive:
                    for member in archive:
                        if not member.isfile():
                            continue
                        filename = Path(member.name).name
                        if filename not in needed:
                            continue
                        index, row = needed.pop(filename)
                        extracted = archive.extractfile(member)
                        if extracted is None:
                            continue
                        _, _, _, audio = transcode_to_pcm16(extracted.read())
                        item = build_fleurs_item(
                            source, config, item_ids[index], row, filename, license_info
                        )
                        variants = [
                            *source.get("variants", []),
                            *config.get("variants", []),
                        ]
                        results[index] = write_item(
                            data_dir,
                            audio,
                            item,
                            variants=variants,
                            reference_external=config.get(
                                "reference_external",
                                source.get("reference_external", False),
                            ),
                            reference_url=config.get(
                                "reference_url", source.get("reference_url")
                            ),
                        )
                        if not needed:
                            break
        if needed:
            raise RuntimeError(
                f"FLEURS archive for {language} was missing: "
                + ", ".join(sorted(needed))
            )
        items.extend(results)
    return items


def acquire_ami(source, data_dir):
    license_info = license_record(source.get("license"), source["id"])
    data_dir = Path(data_dir)
    items = []
    cached = []
    for row_spec in source["items"]:
        cached.append(
            cached_item(
                row_spec["id"],
                data_dir,
                source_id=source["id"],
                description_parts=(
                    f"{source['dataset']} {source['config']} "
                    f"{source['split']} row {row_spec['offset']}",
                    f"revision {source['revision']}",
                ),
            )
        )
    if all(cached):
        return cached
    verify_dataset_revision(source["dataset"], source["revision"])
    for index, row_spec in enumerate(source["items"]):
        if cached[index] is not None:
            items.append(cached[index])
            continue
        query = urllib.parse.urlencode(
            {
                "dataset": source["dataset"],
                "config": source["config"],
                "split": source["split"],
                "offset": row_spec["offset"],
                "length": 1,
                "revision": source["revision"],
            }
        )
        payload = json.loads(
            fetch_bytes(f"https://datasets-server.huggingface.co/rows?{query}")
        )
        row = payload["rows"][0]["row"]
        audio = row["audio"]
        audio_url = audio[0]["src"] if isinstance(audio, list) else audio["src"]
        require_pinned_audio_url(audio_url, source["revision"])
        _, _, _, media = transcode_to_pcm16(fetch_bytes(audio_url))
        item_id = row_spec["id"]
        item = {
            "id": item_id,
            "domain": row_spec.get("domain", "meetings"),
            "session": f"ami-{row['meeting_id']}",
            "split": row_spec.get("corpus_split", "test"),
            "source_id": source["id"],
            "speaker_count": row_spec.get(
                "speaker_count", source.get("speaker_count")
            ),
            "tags": merge_tags(source.get("tags"), row_spec.get("tags")),
            "audio": {"path": f"audio/{item_id}.wav"},
            "source": {
                "description": (
                    f"{source['dataset']} {source['config']} "
                    f"{source['split']} row {row_spec['offset']}; "
                    f"meeting {row['meeting_id']}; speaker {row.get('speaker_id')}; "
                    f"transcoded to mono PCM16; revision {source['revision']}"
                ),
                "url": source.get(
                    "url", "https://huggingface.co/datasets/edinburghcstr/ami"
                ),
            },
            "license": license_info,
            "reference": {
                "kind": "human_verified",
                "segments": [{"language": "en", "text": row["text"]}],
            },
        }
        if row_spec.get("allowed_uses") is not None:
            item["allowed_uses"] = row_spec["allowed_uses"]
        variants = [*source.get("variants", []), *row_spec.get("variants", [])]
        items.append(
            write_item(
                data_dir,
                media,
                item,
                variants=variants,
                reference_external=row_spec.get(
                    "reference_external", source.get("reference_external", False)
                ),
                reference_url=row_spec.get(
                    "reference_url", source.get("reference_url")
                ),
            )
        )
    return items


def _statement_url(payload, revision, label):
    parts = payload if isinstance(payload, list) else [payload]
    for part in parts:
        url = part.get("src")
        if url:
            require_pinned_audio_url(url, revision)
            return url
    raise RuntimeError(f"row has no {label} URL")


def parse_ami_meeting_segments(archive, meeting):
    members = sorted(
        name
        for name in archive.namelist()
        if name.startswith(f"words/{meeting}.") and name.endswith(".words.xml")
    )
    if not members:
        raise RuntimeError(f"no AMI word annotations for meeting {meeting}")
    segments = []
    for member in members:
        filename = Path(member).name
        parts = filename.split(".")
        if len(parts) < 4:
            raise RuntimeError(f"unexpected AMI annotation name {filename!r}")
        speaker = parts[1]
        root = ET.fromstring(archive.read(member))
        turns = []
        for element in root:
            if element.tag.rsplit("}", 1)[-1] != "w":
                continue
            if element.attrib.get("punc") == "true":
                continue
            word = (element.text or "").strip()
            if not word:
                continue
            start = float(element.attrib.get("starttime", "0"))
            end = float(element.attrib.get("endtime", start))
            if turns and start - turns[-1]["end"] <= 2.0:
                turn = turns[-1]
                turn["words"].append(word)
                turn["end"] = max(turn["end"], end)
            else:
                turns.append({"start": start, "end": end, "words": [word]})
        for turn in turns:
            segments.append(
                {
                    "language": "en",
                    "text": " ".join(turn["words"]),
                    "speaker": speaker,
                    "start_ms": int(round(turn["start"] * 1000)),
                    "end_ms": int(round(turn["end"] * 1000)),
                }
            )
    segments.sort(key=lambda segment: (segment["start_ms"], segment["speaker"]))
    return segments, len(members)


def read_tar_members(stream, wanted):
    found = {}
    with tarfile.open(fileobj=stream, mode="r|gz") as archive:
        for member in archive:
            if not member.isfile():
                continue
            name = member.name
            if name.startswith("./"):
                name = name[2:]
            if name not in wanted:
                continue
            extracted = archive.extractfile(member)
            if extracted is not None:
                found[name] = extracted.read()
            if len(found) == len(wanted):
                break
    return found


def fetch_archive_members(urls, wanted):
    last_error = None
    for url in urls:
        def download():
            with fetch(url) as response:
                return read_tar_members(response, wanted)

        try:
            found = _retry_transient_fetch(download, url)
        except Exception as error:
            last_error = error
            print(
                f"archive mirror {url} failed: {error}; trying next mirror",
                flush=True,
            )
            continue
        missing = sorted(set(wanted) - set(found))
        if missing:
            last_error = RuntimeError(f"archive {url} is missing {missing}")
            print(
                f"archive mirror {url} is missing {missing}; trying next mirror",
                flush=True,
            )
            continue
        return found
    raise RuntimeError(
        f"could not fetch archive members from any mirror: {last_error}"
    )


def acquire_ami_full(source, data_dir):
    data_dir = Path(data_dir)
    license_info = license_record(source.get("license"), source["id"])
    annotations_url = source["annotations_url"]
    annotations_sha = source["annotations_sha256"]
    template = source["audio_url_template"]
    items = []
    cached = [
        cached_item(
            spec["id"],
            data_dir,
            source_id=source["id"],
            description_parts=(
                f"AMI Meeting Corpus {spec['meeting']} full meeting",
                f"annotations sha256 {annotations_sha}",
            ),
        )
        for spec in source["items"]
    ]
    if all(cached):
        return cached

    annotations = fetch_bytes(annotations_url)
    actual_sha = sha256(annotations)
    if actual_sha != annotations_sha:
        raise RuntimeError(
            f"AMI annotations checksum mismatch: expected {annotations_sha}, "
            f"got {actual_sha}"
        )
    archive = zipfile.ZipFile(io.BytesIO(annotations))
    archive_urls = source.get("audio_archive_urls", [])
    archive_member_template = source.get("audio_archive_member_template")
    archive_audio = {}
    if archive_urls:
        if not archive_member_template:
            raise RuntimeError(
                f"source {source['id']!r} needs audio_archive_member_template "
                "when audio_archive_urls is set"
            )
        missing = [
            spec for index, spec in enumerate(source["items"]) if cached[index] is None
        ]
        if missing:
            wanted = {
                archive_member_template.format(meeting=spec["meeting"]): spec["meeting"]
                for spec in missing
            }
            found = fetch_archive_members(archive_urls, set(wanted))
            archive_audio = {
                meeting: found[member] for member, meeting in wanted.items()
            }
    fallback_templates = [
        template,
        *source.get("audio_url_fallbacks", []),
    ]
    for index, spec in enumerate(source["items"]):
        if cached[index] is not None:
            items.append(cached[index])
            continue
        item_id = spec["id"]
        meeting = spec["meeting"]
        if archive_audio:
            member = archive_member_template.format(meeting=meeting)
            audio_url = f"{archive_urls[0]}#{member}"
            raw_audio = archive_audio[meeting]
        else:
            audio_url = None
            raw_audio = None
            last_error = None
            for candidate_template in fallback_templates:
                candidate = candidate_template.format(meeting=meeting)
                if not candidate.startswith("https://"):
                    raise RuntimeError(f"AMI audio URL must use https: {candidate}")
                try:
                    raw_audio = fetch_bytes(candidate)
                    audio_url = candidate
                    break
                except Exception as error:
                    last_error = error
                    print(
                        f"AMI audio mirror {candidate} failed: {error}; "
                        "trying next mirror",
                        flush=True,
                    )
            if audio_url is None:
                raise RuntimeError(
                    f"all AMI audio mirrors failed for {meeting}: {last_error}"
                )
        segments, speaker_count = parse_ami_meeting_segments(archive, meeting)
        channels, rate, pcm, audio = transcode_to_pcm16(raw_audio)
        seconds = duration_seconds(rate, channels, 2, pcm)
        default_tags = {
            "length": length_label(seconds),
            "noise": "clean",
            "extra": {"speech": ["conversation"]},
        }
        tags = merge_tags(default_tags, source.get("tags"), spec.get("tags"))
        source_url = source.get("url", "https://groups.inf.ed.ac.uk/ami/corpus/")
        item = {
            "id": item_id,
            "domain": spec.get("domain", "meetings"),
            "session": f"ami-{meeting}",
            "split": spec.get("corpus_split", "test"),
            "source_id": source["id"],
            "speaker_count": speaker_count,
            "tags": tags,
            "audio": {"path": f"audio/{item_id}.wav"},
            "source": {
                "description": (
                    f"AMI Meeting Corpus {meeting} full meeting ({audio_url}); "
                    f"speakers {speaker_count}; duration {seconds:.1f}s; "
                    f"manual word annotations {annotations_url} "
                    f"sha256 {annotations_sha}; transcoded to mono PCM16"
                ),
                "url": source_url,
            },
            "license": license_info,
            "reference": {"kind": "human_verified", "segments": segments},
        }
        if spec.get("allowed_uses") is not None:
            item["allowed_uses"] = spec["allowed_uses"]
        variants = [*source.get("variants", []), *spec.get("variants", [])]
        items.append(
            write_item(
                data_dir,
                audio,
                item,
                variants=variants,
                reference_external=spec.get(
                    "reference_external", source.get("reference_external", False)
                ),
                reference_url=spec.get(
                    "reference_url", source.get("reference_url")
                ),
            )
        )
    return items


TEXTGRID_INTERVAL = re.compile(
    r'xmin\s*=\s*([0-9.eE+-]+)\s+xmax\s*=\s*([0-9.eE+-]+)\s+'
    r'text\s*=\s*"((?:[^"\\]|\\.)*)"'
)


def parse_textgrid(content, speaker):
    text = content.decode("utf-8")
    segments = []
    for match in TEXTGRID_INTERVAL.finditer(text):
        start = float(match.group(1))
        end = float(match.group(2))
        words = match.group(3).replace('\\"', '"')
        words = re.sub(r"<[^>]*>", " ", words)
        words = re.sub(r"\s+", " ", words).strip()
        if not words:
            continue
        segments.append(
            {
                "language": "en",
                "text": words,
                "speaker": speaker,
                "start_ms": int(round(start * 1000)),
                "end_ms": int(round(end * 1000)),
            }
        )
    segments.sort(key=lambda segment: (segment["start_ms"], segment["speaker"]))
    return segments


def mix_audio_tracks(tracks):
    if len(tracks) == 1:
        channels, rate, pcm, audio = transcode_to_pcm16(tracks[0])
        return channels, rate, pcm, audio
    ffmpeg = os.environ.get("FFMPEG", "ffmpeg")
    with tempfile.TemporaryDirectory() as directory:
        directory = Path(directory)
        inputs = []
        for index, data in enumerate(tracks):
            path = directory / f"track{index}.wav"
            path.write_bytes(data)
            inputs.append(path)
        output = directory / "mixed.wav"
        command = [ffmpeg, "-y", "-loglevel", "error"]
        for path in inputs:
            command.extend(["-i", str(path)])
        command.extend(
            [
                "-filter_complex",
                f"amix=inputs={len(inputs)}:duration=longest:normalize=0",
                "-ac",
                "1",
                "-ar",
                "16000",
                "-c:a",
                "pcm_s16le",
                str(output),
            ]
        )
        try:
            subprocess.run(command, check=True, capture_output=True, text=True)
        except FileNotFoundError as error:
            raise RuntimeError(
                "ffmpeg is required to mix speaker tracks; install ffmpeg "
                "or set FFMPEG to its path"
            ) from error
        except subprocess.CalledProcessError as error:
            raise RuntimeError(
                f"ffmpeg failed mixing speaker tracks: {error.stderr.strip()}"
            ) from error
        return transcode_to_pcm16(output.read_bytes())


def decode_channel0_file(path):
    """Decode any FFmpeg-supported recording to mono PCM16 using channel 0."""
    ffmpeg = os.environ.get("FFMPEG", "ffmpeg")
    with tempfile.TemporaryDirectory() as directory:
        output = Path(directory) / "channel0.wav"
        command = [
            ffmpeg,
            "-y",
            "-loglevel",
            "error",
            "-i",
            str(path),
            "-af",
            "pan=mono|c0=c0",
            "-ar",
            "16000",
            "-ac",
            "1",
            "-c:a",
            "pcm_s16le",
            str(output),
        ]
        try:
            subprocess.run(command, check=True, capture_output=True, text=True)
        except FileNotFoundError as error:
            raise RuntimeError(
                "ffmpeg is required to decode AISHELL-4 audio; install ffmpeg "
                "or set FFMPEG to its path"
            ) from error
        except subprocess.CalledProcessError as error:
            raise RuntimeError(
                f"ffmpeg failed decoding channel 0: {error.stderr.strip()}"
            ) from error
        return transcode_to_pcm16(output.read_bytes())


def decode_channel0_bytes(audio, suffix=".flac"):
    with tempfile.TemporaryDirectory() as directory:
        source = Path(directory) / f"input{suffix}"
        source.write_bytes(audio)
        return decode_channel0_file(source)


def clean_aishell_text(text):
    text = text.replace('\\"', '"')
    text = re.sub(r"<[^>]*>", "", text)
    return re.sub(r"\s+", " ", text).strip()


_AISHELL_TIER = re.compile(r"item\s*\[\d+\]\s*:")
_AISHELL_NAME = re.compile(r'^\s*name\s*=\s*"((?:[^"\\]|\\.)*)"', re.MULTILINE)
_AISHELL_INTERVAL = re.compile(
    r'xmin\s*=\s*([0-9.eE+-]+)\s+xmax\s*=\s*([0-9.eE+-]+)\s+'
    r'text\s*=\s*"((?:[^"\\]|\\.)*)"',
    re.DOTALL,
)


def parse_aishell_textgrid(content):
    """Parse an AISHELL-4 TextGrid into speaker-labelled Chinese turns."""
    text = content.decode("utf-8")
    tier_matches = list(_AISHELL_TIER.finditer(text))
    segments = []
    speakers = set()
    for index, match in enumerate(tier_matches):
        end = (
            tier_matches[index + 1].start()
            if index + 1 < len(tier_matches)
            else len(text)
        )
        block = text[match.end() : end]
        name_match = _AISHELL_NAME.search(block)
        speaker = (
            clean_aishell_text(name_match.group(1)) if name_match else f"speaker-{index + 1}"
        )
        for interval in _AISHELL_INTERVAL.finditer(block):
            words = clean_aishell_text(interval.group(3))
            if not words or not any(character.isalnum() for character in words):
                continue
            start = float(interval.group(1))
            finish = float(interval.group(2))
            speakers.add(speaker)
            segments.append(
                {
                    "language": "zh",
                    "text": words,
                    "speaker": speaker,
                    "start_ms": int(round(start * 1000)),
                    "end_ms": int(round(finish * 1000)),
                }
            )
    segments.sort(key=lambda segment: (segment["start_ms"], segment["speaker"]))
    return segments, len(speakers)


def acquire_aishell4(source, data_dir):
    data_dir = Path(data_dir)
    license_info = license_record(source.get("license"), source["id"])
    archive_url = source["archive_url"]
    items = []
    cached = [
        cached_item(
            spec["id"],
            data_dir,
            source_id=source["id"],
            description_parts=(
                f"AISHELL-4 test archive member {spec['meeting']}",
                f"archive {archive_url}",
            ),
        )
        for spec in source["items"]
    ]
    if all(cached):
        return cached
    needed = {
        spec["meeting"]
        for spec, existing in zip(source["items"], cached)
        if existing is None
    }
    textgrids = {}
    audio_paths = {}
    with tempfile.TemporaryDirectory() as directory:
        temporary = Path(directory)
        with fetch(archive_url) as response:
            with tarfile.open(fileobj=response, mode="r|gz") as archive:
                for member in archive:
                    if not member.isfile():
                        continue
                    member_path = Path(member.name)
                    meeting = member_path.stem
                    if meeting not in needed:
                        continue
                    if member_path.suffix == ".TextGrid":
                        extracted = archive.extractfile(member)
                        if extracted is not None:
                            textgrids[meeting] = extracted.read()
                    elif member_path.suffix.lower() in (".flac", ".wav"):
                        extracted = archive.extractfile(member)
                        if extracted is not None:
                            destination = temporary / member_path.name
                            with destination.open("wb") as output:
                                shutil.copyfileobj(extracted, output)
                            audio_paths[meeting] = destination
                    if all(
                        name in textgrids and name in audio_paths for name in needed
                    ):
                        break
        missing = sorted(
            name
            for name in needed
            if name not in textgrids or name not in audio_paths
        )
        if missing:
            raise RuntimeError(
                f"AISHELL-4 archive {archive_url} was missing meeting(s): "
                + ", ".join(missing)
            )
        for index, spec in enumerate(source["items"]):
            if cached[index] is not None:
                items.append(cached[index])
                continue
            item_id = spec["id"]
            meeting = spec["meeting"]
            segments, speaker_count = parse_aishell_textgrid(textgrids[meeting])
            if not segments:
                raise RuntimeError(
                    f"AISHELL-4 meeting {meeting!r} has no usable transcript turns"
                )
            channels, rate, pcm, audio = decode_channel0_file(audio_paths[meeting])
            seconds = duration_seconds(rate, channels, 2, pcm)
            default_tags = {
                "length": length_label(seconds),
                "noise": "distant",
                "extra": {
                    "speech": ["conversation"],
                    "microphone": ["array_channel0"],
                },
            }
            tags = merge_tags(default_tags, source.get("tags"), spec.get("tags"))
            item = {
                "id": item_id,
                "domain": spec.get("domain", "meetings"),
                "session": f"aishell4-{meeting}",
                "split": spec.get("corpus_split", "test"),
                "source_id": source["id"],
                "speaker_count": speaker_count,
                "tags": tags,
                "audio": {"path": f"audio/{item_id}.wav"},
                "source": {
                    "description": (
                        f"AISHELL-4 test archive member {meeting}; "
                        f"archive {archive_url}; first channel decoded from "
                        f"8-channel array recording to mono PCM16; speakers "
                        f"{speaker_count}; duration {seconds:.1f}s; manual "
                        "TextGrid transcript"
                    ),
                    "url": source.get("url", "https://openslr.org/111/"),
                },
                "license": license_info,
                "reference": {"kind": "human_verified", "segments": segments},
            }
            if spec.get("allowed_uses") is not None:
                item["allowed_uses"] = spec["allowed_uses"]
            variants = [*source.get("variants", []), *spec.get("variants", [])]
            items.append(
                write_item(
                    data_dir,
                    audio,
                    item,
                    variants=variants,
                    reference_external=spec.get(
                        "reference_external", source.get("reference_external", True)
                    ),
                    reference_url=spec.get(
                        "reference_url", source.get("reference_url")
                    ),
                )
            )
    return items


def acquire_primock(source, data_dir):
    data_dir = Path(data_dir)
    license_info = license_record(source.get("license"), source["id"])
    revision = source["revision"]
    items = []
    for spec in source["items"]:
        item_id = spec["id"]
        consultation = spec["consultation"]
        cached = cached_item(
            item_id,
            data_dir,
            source_id=source["id"],
            description_parts=(
                f"PriMock57 {consultation} mock primary-care consultation",
                f"revision {revision}",
            ),
        )
        if cached is not None:
            items.append(cached)
            continue
        tracks = []
        segments = []
        for role, speaker in (("doctor", "Doctor"), ("patient", "Patient")):
            audio_url = (
                f"https://media.githubusercontent.com/media/savkov/primock57/"
                f"{revision}/audio/{consultation}_{role}.wav"
            )
            transcript_url = (
                f"https://raw.githubusercontent.com/savkov/primock57/"
                f"{revision}/transcripts/{consultation}_{role}.TextGrid"
            )
            tracks.append(fetch_bytes(audio_url))
            segments.extend(parse_textgrid(fetch_bytes(transcript_url), speaker))
        segments.sort(key=lambda segment: (segment["start_ms"], segment["speaker"]))
        channels, rate, pcm, audio = mix_audio_tracks(tracks)
        seconds = duration_seconds(rate, channels, 2, pcm)
        default_tags = {
            "length": length_label(seconds),
            "noise": "clean",
            "extra": {
                "speech": ["conversation"],
                "clinical": ["true"],
                # PriMock57 is performed by actors as mock consultations; no
                # real patient audio is used.
                "recording_source": ["acted_mock"],
            },
        }
        tags = merge_tags(default_tags, source.get("tags"), spec.get("tags"))
        item = {
            "id": item_id,
            "domain": spec.get("domain", "therapy"),
            "session": f"primock57-{consultation}",
            "split": spec.get("corpus_split", "test"),
            "source_id": source["id"],
            "speaker_count": 2,
            "tags": tags,
            "audio": {"path": f"audio/{item_id}.wav"},
            "source": {
                "description": (
                    f"PriMock57 {consultation} mock primary-care consultation; "
                    f"doctor and patient tracks mixed; duration {seconds:.1f}s; "
                    f"manual TextGrid transcripts; revision {revision}; "
                    "transcoded to mono PCM16"
                ),
                "url": source.get(
                    "url", "https://github.com/savkov/primock57"
                ),
            },
            "license": license_info,
            "reference": {"kind": "human_verified", "segments": segments},
        }
        if spec.get("allowed_uses") is not None:
            item["allowed_uses"] = spec["allowed_uses"]
        variants = [*source.get("variants", []), *spec.get("variants", [])]
        items.append(
            write_item(
                data_dir,
                audio,
                item,
                variants=variants,
                reference_external=spec.get(
                    "reference_external", source.get("reference_external", False)
                ),
                reference_url=spec.get(
                    "reference_url", source.get("reference_url")
                ),
            )
        )
    return items


def acquire_summe(source, data_dir):
    data_dir = Path(data_dir)
    license_info = license_record(source.get("license"), source["id"])
    revision = source["revision"]
    items = []
    cached = [
        cached_item(
            spec["id"],
            data_dir,
            source_id=source["id"],
            description_parts=(
                f"SUMM-RE {spec['meeting_id']}",
                f"revision {revision}",
            ),
        )
        for spec in source["items"]
    ]
    if all(cached):
        return cached
    verify_dataset_revision(source["dataset"], revision)
    rows_spec = source.get("rows", {})
    query = urllib.parse.urlencode(
        {
            "dataset": source["dataset"],
            "config": source["config"],
            "split": source["split"],
            "offset": rows_spec.get("offset", 0),
            "length": rows_spec.get("length", 10),
            "revision": revision,
        }
    )
    payload = json.loads(
        fetch_bytes(f"https://datasets-server.huggingface.co/rows?{query}")
    )
    rows_by_meeting = {}
    for entry in payload.get("rows", []):
        row = entry["row"]
        rows_by_meeting.setdefault(row["meeting_id"], []).append(row)

    for index, spec in enumerate(source["items"]):
        if cached[index] is not None:
            items.append(cached[index])
            continue
        item_id = spec["id"]
        meeting_id = spec["meeting_id"]
        rows = rows_by_meeting.get(meeting_id)
        if not rows:
            raise RuntimeError(
                f"SUMM-RE rows did not include meeting {meeting_id!r}"
            )
        tracks = []
        segments = []
        speakers = set()
        for row in rows:
            speaker_id = row["speaker_id"]
            speakers.add(speaker_id)
            audio_url = _statement_url(row["audio"], revision, "SUMM-RE audio")
            tracks.append(fetch_bytes(audio_url))
            for segment in row.get("segments", []):
                text = (segment.get("transcript") or "").strip()
                if not text:
                    continue
                segments.append(
                    {
                        "language": source.get("language", "fr"),
                        "text": text,
                        "speaker": speaker_id,
                        "start_ms": int(round(float(segment["start"]) * 1000)),
                        "end_ms": int(round(float(segment["end"]) * 1000)),
                    }
                )
        segments.sort(key=lambda segment: (segment["start_ms"], segment["speaker"]))
        channels, rate, pcm, audio = mix_audio_tracks(tracks)
        seconds = duration_seconds(rate, channels, 2, pcm)
        default_tags = {
            "length": length_label(seconds),
            "noise": "clean",
            "extra": {"speech": ["conversation"]},
        }
        tags = merge_tags(default_tags, source.get("tags"), spec.get("tags"))
        item = {
            "id": item_id,
            "domain": spec.get("domain", "meetings"),
            "session": f"summre-{meeting_id}",
            "split": spec.get("corpus_split", "test"),
            "source_id": source["id"],
            "speaker_count": len(speakers),
            "tags": tags,
            "audio": {"path": f"audio/{item_id}.wav"},
            "source": {
                "description": (
                    f"SUMM-RE {meeting_id} conversation mixed from "
                    f"{len(tracks)} speaker track(s); speakers {len(speakers)}; "
                    f"duration {seconds:.1f}s; {source['config']} "
                    f"{source['split']} rows; revision {revision}; "
                    "transcoded to mono PCM16"
                ),
                "url": source.get(
                    "url", "https://huggingface.co/datasets/linagora/SUMM-RE"
                ),
            },
            "license": license_info,
            "reference": {"kind": "human_verified", "segments": segments},
        }
        if spec.get("allowed_uses") is not None:
            item["allowed_uses"] = spec["allowed_uses"]
        variants = [*source.get("variants", []), *spec.get("variants", [])]
        items.append(
            write_item(
                data_dir,
                audio,
                item,
                variants=variants,
                reference_external=spec.get(
                    "reference_external", source.get("reference_external", True)
                ),
                reference_url=spec.get(
                    "reference_url", source.get("reference_url")
                ),
            )
        )
    return items


def read_wave(path):
    with wave.open(str(path), "rb") as wav:
        params = (
            wav.getnchannels(),
            wav.getsampwidth(),
            wav.getframerate(),
        )
        frames = wav.readframes(wav.getnframes())
    return params, frames


def shift_segment(segment, offset_ms, prefix=None, fallback_speaker=None):
    shifted = copy.deepcopy(segment)
    if shifted.get("start_ms") is not None:
        shifted["start_ms"] += offset_ms
    if shifted.get("end_ms") is not None:
        shifted["end_ms"] += offset_ms
    for word in shifted.get("words") or []:
        word["start_ms"] += offset_ms
        word["end_ms"] += offset_ms
    if shifted.get("speaker") is not None:
        if prefix:
            shifted["speaker"] = f"{prefix}:{shifted['speaker']}"
    elif fallback_speaker is not None:
        shifted["speaker"] = fallback_speaker
    return shifted


def acquire_composed(spec, source_items, source, data_dir):
    data_dir = Path(data_dir)
    if spec.get("item_ids"):
        by_id = {item["id"]: item for item in source_items}
        chosen = []
        for item_id in spec["item_ids"]:
            if item_id not in by_id:
                raise RuntimeError(
                    f"composed item {spec['id']!r} references unknown "
                    f"source item {item_id!r}"
                )
            chosen.append(by_id[item_id])
    else:
        chosen = []
        for language in spec["languages"]:
            match = next(
                (
                    item
                    for item in source_items
                    if reference_segments(item, data_dir)
                    and reference_segments(item, data_dir)[0]["language"]
                    == language
                ),
                None,
            )
            if match is None:
                raise RuntimeError(f"no source item available for {language}")
            chosen.append(match)
    repeat = int(spec.get("repeat", 1))
    if repeat < 1:
        raise RuntimeError("composed repeat must be positive")
    target_split = spec.get("corpus_split", chosen[0]["split"])
    if any(item["split"] != target_split for item in chosen):
        raise RuntimeError(
            f"composed item {spec['id']!r} crosses dev and test splits"
        )
    chosen_sessions = {item["session"] for item in chosen}
    if len(chosen_sessions) == 1:
        # Reusing one recording (for example repeated meetings) stays in the
        # source session so uncertainty estimates do not treat it as independent.
        composed_session = next(iter(chosen_sessions))
    else:
        composed_session = spec.get("session")
        if not composed_session:
            raise RuntimeError(
                f"composed item {spec['id']!r} needs a session when joining "
                "multiple source sessions"
            )
    sequence = chosen * repeat
    source_ids = [item["id"] for item in sequence]
    description = (
        "composed from "
        + ", ".join(source_ids)
        + "; human-verified segments shifted by concatenation offsets"
    )
    cached = cached_item(
        spec["id"],
        data_dir,
        source_id=source["id"],
        description_parts=(f"composed from {', '.join(source_ids)}",),
    )
    if cached is not None:
        return cached

    params = None
    pieces = []
    silence = b""
    total_frames = 0
    distinct_ids = list(dict.fromkeys(source_ids))
    use_prefix = len(distinct_ids) > 1
    segments = []
    for index, item in enumerate(sequence):
        current, frames = read_wave(data_dir / item["audio"]["path"])
        if params is None:
            params = current
            channels, width, rate = params
            silence = b"\x00" * (channels * width * rate // 4)
        elif current != params:
            raise RuntimeError("composed sources have different WAV formats")
        if index:
            pieces.append(silence)
            total_frames += rate // 4
        start_ms = int(round(total_frames / rate * 1000))
        pieces.append(frames)
        total_frames += len(frames) // (channels * width)
        prefix = item["id"] if use_prefix else None
        fallback = (
            f"S{index + 1}" if spec.get("label_turns") else None
        )
        for segment in reference_segments(item, data_dir):
            segments.append(
                shift_segment(segment, start_ms, prefix, fallback)
            )
    media = b"".join(pieces)

    buffer = io.BytesIO()
    with wave.open(buffer, "wb") as wav:
        wav.setnchannels(params[0])
        wav.setsampwidth(params[1])
        wav.setframerate(params[2])
        wav.writeframes(media)

    seconds = total_frames / rate
    minimum = spec.get("min_duration_seconds")
    if minimum is not None and seconds < float(minimum):
        raise RuntimeError(
            f"composed item {spec['id']!r} is {seconds:.1f}s, "
            f"below required {float(minimum):.1f}s"
        )
    duration_tags = []
    if seconds >= 3600:
        duration_tags.append("over_1h")
    if seconds >= 7200:
        duration_tags.append("over_2h")
    default_tags = {"length": length_label(seconds)}
    extra_tags = {}
    if duration_tags:
        extra_tags["duration"] = duration_tags
    if spec.get("label_turns"):
        extra_tags["speech"] = ["conversation"]
    if extra_tags:
        default_tags["extra"] = extra_tags
    tags = merge_tags(default_tags, source.get("tags"), spec.get("tags"))

    item_id = spec["id"]
    license_info = license_record(source.get("license"), source["id"])
    speakers = {
        segment["speaker"]
        for segment in segments
        if segment.get("speaker") is not None
    }
    speaker_count = spec.get("speaker_count")
    if speaker_count is None:
        speaker_count = len(speakers) or source.get("speaker_count")
    item = {
        "id": item_id,
        "domain": spec.get("domain", "mixed"),
        "session": composed_session,
        "split": target_split,
        "origin": "composed",
        "source_id": source["id"],
        "speaker_count": speaker_count,
        "tags": tags,
        "audio": {"path": f"audio/{item_id}.wav"},
        "source": {
            "description": description + f"; duration {seconds:.1f}s",
            "url": source.get(
                "url", "https://huggingface.co/datasets/google/fleurs"
            ),
        },
        "license": license_info,
        "reference": {"kind": "human_verified", "segments": segments},
    }
    if spec.get("allowed_uses") is not None:
        item["allowed_uses"] = spec["allowed_uses"]
    variants = [*source.get("variants", []), *spec.get("variants", [])]
    return write_item(
        data_dir,
        buffer.getvalue(),
        item,
        variants=variants,
        reference_external=spec.get(
            "reference_external", source.get("reference_external", False)
        ),
        reference_url=spec.get("reference_url", source.get("reference_url")),
    )


def acquire_derived(spec, source_items, source, data_dir):
    data_dir = Path(data_dir)
    source_item_id = spec["item_id"]
    source_item = next(
        (item for item in source_items if item["id"] == source_item_id), None
    )
    if source_item is None:
        raise RuntimeError(
            f"derived item {spec['id']!r} references unknown source item "
            f"{source_item_id!r}"
        )
    transform_name = spec.get("transform")
    transform = resolve_transform(transform_name)
    split = spec.get("corpus_split", source_item["split"])
    if source_item["split"] != split:
        raise RuntimeError(
            f"derived item {spec['id']!r} would move {source_item_id!r} "
            "across dev and test splits"
        )
    cached = cached_item(
        spec["id"],
        data_dir,
        source_id=source["id"],
        description_parts=(
            f"derived {transform_name} audio from {source_item_id}",
            "human-verified reference from source",
        ),
    )
    if cached is not None:
        return cached
    audio = transform_audio(
        (data_dir / source_item["audio"]["path"]).read_bytes(), transform_name
    )
    segments = copy.deepcopy(reference_segments(source_item, data_dir))
    tags = merge_tags(
        source_item.get("tags"),
        {"noise": transform["noise"]},
        spec.get("tags"),
    )
    extra = copy.deepcopy(tags.get("extra", {}))
    for key, values in transform.get("extra", {}).items():
        bucket = extra.setdefault(key, [])
        for value in values:
            if value not in bucket:
                bucket.append(value)
    for key, values in spec.get("extra_tags", {}).items():
        bucket = extra.setdefault(key, [])
        for value in values:
            if value not in bucket:
                bucket.append(value)
    derived_from = extra.setdefault("derived_from", [])
    if source_item_id not in derived_from:
        derived_from.append(source_item_id)
    derivation = extra.setdefault("derivation", [])
    if transform["derivation"] not in derivation:
        derivation.append(transform["derivation"])
    tags["extra"] = extra
    item_id = spec["id"]
    description = (
        f"{transform['description']} applied to source item {source_item_id}; "
        f"{source_item.get('source', {}).get('description', '')}"
    ).strip()
    license_info = copy.deepcopy(
        source_item.get("license") or license_record(source.get("license"), source["id"])
    )
    item = {
        "id": item_id,
        "domain": spec.get("domain", source_item.get("domain", "misc")),
        "session": source_item["session"],
        "split": split,
        "origin": "composed",
        "source_id": source["id"],
        "speaker_count": source_item.get("speaker_count"),
        "tags": tags,
        "audio": {"path": f"audio/{item_id}.wav"},
        "source": {
            "description": description,
            "url": source_item.get("source", {}).get(
                "url", source.get("url", "")
            ),
        },
        "license": license_info,
        "reference": {"kind": "human_verified", "segments": segments},
    }
    if spec.get("allowed_uses") is not None:
        item["allowed_uses"] = spec["allowed_uses"]
    return write_item(
        data_dir,
        audio,
        item,
        variants=[*source.get("variants", []), *spec.get("variants", [])],
        reference_external=spec.get(
            "reference_external",
            "file" in source_item.get("reference", {}),
        ),
        reference_url=spec.get("reference_url", source.get("reference_url")),
    )


def _placeholder_keyterm_wav(item_id, mode="tone"):
    frames = 4000
    rate = 16000
    if mode == "silence":
        pcm = b"\x00\x00" * frames
    elif mode == "noise":
        seed = int(hashlib.sha256(item_id.encode("utf-8")).hexdigest()[:8], 16) or 1
        samples = []
        for _ in range(frames):
            seed = (1103515245 * seed + 12345) & 0x7FFFFFFF
            value = int(((seed >> 8) % 2401) - 1200)
            samples.append(value)
        pcm = struct.pack(f"<{frames}h", *samples)
    elif mode == "tone":
        pcm = struct.pack(
            f"<{frames}h",
            *[
                int(round(1200 * math.sin(2 * math.pi * 440 * index / rate)))
                for index in range(frames)
            ],
        )
    else:
        raise RuntimeError(f"unknown synthetic keyterm audio mode {mode!r}")
    return encode_pcm16_wav(1, rate, pcm)


def _normalize_keyterm_terms(raw_terms, item_id):
    if not isinstance(raw_terms, list) or not raw_terms:
        raise RuntimeError(f"item {item_id!r} keyterms.terms must be a non-empty list")
    normalized = []
    for entry in raw_terms:
        if isinstance(entry, str):
            term, alternates = entry, []
        elif isinstance(entry, dict):
            term = entry.get("term")
            alternates = entry.get("alternates", [])
        else:
            raise RuntimeError(f"item {item_id!r} has invalid keyterm entry {entry!r}")
        if not isinstance(term, str) or not term.strip():
            raise RuntimeError(f"item {item_id!r} keyterm needs a non-empty term")
        if not isinstance(alternates, list) or any(
            not isinstance(value, str) or not value.strip() for value in alternates
        ):
            raise RuntimeError(
                f"item {item_id!r} keyterm alternates must be non-empty strings"
            )
        normalized.append({"term": term.strip(), "alternates": [v.strip() for v in alternates]})
    return normalized


def acquire_synthetic_keyterms(source, data_dir):
    """Build synthetic key-term items without downloading bulk data.

    Spoken/distractor scripts live in the acquisition spec. A reviewed local clip
    under ``<data_dir>/clips/<item_id>.wav`` is used when present; otherwise a
    small deterministic placeholder WAV (tone, noise, or silence) is generated
    for pipeline wiring. Real clips must be generated/reviewed manually.
    """
    data_dir = Path(data_dir)
    license_info = license_record(source.get("license"), source["id"])
    items = []
    for spec in source.get("items", []):
        item_id = spec.get("id")
        if not isinstance(item_id, str) or not item_id.strip():
            raise RuntimeError("synthetic keyterm item needs an id")
        language = spec.get("language")
        if not isinstance(language, str) or not language.strip():
            raise RuntimeError(f"item {item_id!r} needs a language")
        metadata = spec.get("keyterms", spec)
        if not isinstance(metadata, dict):
            raise RuntimeError(f"item {item_id!r} keyterms must be an object")
        kind = metadata.get("kind")
        if kind not in ("term", "distractor"):
            raise RuntimeError(f"item {item_id!r} has unknown keyterm kind {kind!r}")
        text = spec.get("text")
        if not isinstance(text, str) or not text.strip():
            raise RuntimeError(f"item {item_id!r} needs reference text")
        terms = _normalize_keyterm_terms(metadata.get("terms"), item_id)
        split = spec.get("split", "test")
        noise = spec.get("noise", "clean")
        audio_mode = spec.get("audio", "tone")
        local_clip = data_dir / "clips" / f"{item_id}.wav"
        placeholder = not local_clip.is_file()
        if not placeholder:
            audio = local_clip.read_bytes()
            audio_origin_note = f"local reviewed clip clips/{item_id}.wav"
        else:
            audio = _placeholder_keyterm_wav(item_id, audio_mode)
            audio_origin_note = (
                f"deterministic placeholder {audio_mode} audio for pipeline wiring; "
                "replace with manually generated/reviewed clips before measurement"
            )
        tags = merge_tags(
            source.get("tags"),
            spec.get("tags"),
            {"length": "short", "noise": noise},
        )
        extra = dict(tags.get("extra", {}))
        extra["recording_source"] = ["synthetic"]
        extra.setdefault("speech", ["synthetic_keyterm_script"])
        extra["keyterm_kind"] = [kind]
        if placeholder:
            extra["placeholder_audio"] = ["true"]
        tags["extra"] = extra
        item = {
            "id": item_id,
            "domain": spec.get("domain", source.get("domain", "keyterms")),
            "session": spec.get("session", f"keyterms-{item_id}"),
            "split": split,
            "origin": spec.get("origin", "composed"),
            "source_id": source["id"],
            "speaker_count": 1,
            "tags": tags,
            "audio": {"path": f"audio/{item_id}.wav"},
            "source": {
                "description": (
                    f"synthetic key-term {kind} script in {language}; "
                    f"{audio_origin_note}; no real patient data"
                ),
                "url": source.get("url", ""),
            },
            "license": license_info,
            "reference": {
                "kind": "model_generated" if placeholder else "human_verified",
                "segments": [{"language": language, "text": text}],
            },
            "keyterms": {"kind": kind, "terms": terms},
        }
        if spec.get("allowed_uses") is not None:
            item["allowed_uses"] = spec["allowed_uses"]
        items.append(write_item(data_dir, audio, item))
    return items


_CHARACTER_SCORED_LANGUAGES = (
    "zh",
    "cmn",
    "yue",
    "ja",
    "th",
    "lo",
    "km",
    "my",
    "bo",
)
_APOSTROPHES = ("'", "\u2019", "\u02bc")


def _base_language(language):
    return re.split(r"[-_]", str(language or ""), maxsplit=1)[0].lower()


def _is_combining_mark(character):
    return unicodedata.category(character).startswith("M")


def _strip_combining(text):
    return "".join(
        character
        for character in unicodedata.normalize("NFD", text)
        if not _is_combining_mark(character)
    )


def _collapse_dotted_initialisms(text):
    characters = list(text)
    output = []
    index = 0
    while index < len(characters):
        if characters[index].isalpha() and characters[index + 1 : index + 2] == ["."]:
            cursor = index
            letters = 0
            while (
                cursor + 1 < len(characters)
                and characters[cursor].isalpha()
                and characters[cursor + 1] == "."
            ):
                letters += 1
                cursor += 2
            if letters >= 2:
                output.extend(characters[index:cursor:2])
                index = cursor
                continue
        output.append(characters[index])
        index += 1
    return "".join(output)


def _apply_language_rules(text, language):
    if language == "en":
        return _strip_combining(text)
    if language == "de":
        return (
            text.replace("ß", "ss")
            .replace("ä", "ae")
            .replace("ö", "oe")
            .replace("ü", "ue")
        )
    if language == "el":
        return _strip_combining(text).replace("ς", "σ")
    if language == "tr":
        return text.replace("\u0307", "")
    if language == "ru":
        return text.replace("ё", "е")
    if language == "ar":
        return _strip_combining(text).translate(
            str.maketrans({"أ": "ا", "إ": "ا", "آ": "ا", "ٱ": "ا", "ة": "ه", "ى": "ي"})
        )
    if language == "fa":
        return _strip_combining(text.replace("\u200c", "")).translate(
            str.maketrans(
                {
                    "أ": "ا",
                    "إ": "ا",
                    "آ": "ا",
                    "ٱ": "ا",
                    "ة": "ه",
                    "ي": "ی",
                    "ى": "ی",
                    "ی": "ی",
                    "ك": "ک",
                    "ک": "ک",
                }
            )
        )
    return text


def _word_tokens(text):
    tokens = []
    current = []
    for character in text:
        if character.isalnum() or _is_combining_mark(character):
            current.append(character)
        elif character in _APOSTROPHES:
            continue
        elif current:
            tokens.append("".join(current))
            current = []
    if current:
        tokens.append("".join(current))
    return tokens


def _character_tokens(text):
    tokens = []
    for character in text:
        if character.isalnum():
            tokens.append(character)
        elif _is_combining_mark(character) and tokens:
            tokens[-1] += character
    return tokens


def _normalized_words(text, language):
    base = _base_language(language)
    composed = _collapse_dotted_initialisms(
        unicodedata.normalize("NFKC", str(text)).lower()
    )
    processed = _apply_language_rules(composed, base)
    if base in _CHARACTER_SCORED_LANGUAGES:
        return _character_tokens(processed)
    return _word_tokens(processed)


def _reference_contains_term(segments, term):
    for segment in segments:
        language = segment.get("language", "")
        haystack = _normalized_words(segment.get("text", ""), language)
        needle = _normalized_words(term, language)
        if (
            needle
            and len(haystack) >= len(needle)
            and any(
                haystack[index : index + len(needle)] == needle
                for index in range(len(haystack) - len(needle) + 1)
            )
        ):
            return True
    return False


def validate_keyterms_item(item, segments):
    keyterms = item.get("keyterms")
    if keyterms is None:
        return
    if not isinstance(keyterms, dict):
        raise RuntimeError(f"item {item['id']!r} keyterms must be an object")
    kind = keyterms.get("kind")
    if kind not in ("term", "distractor"):
        raise RuntimeError(
            f"item {item['id']!r} keyterms kind must be term or distractor"
        )
    terms = keyterms.get("terms")
    if not isinstance(terms, list) or not terms:
        raise RuntimeError(f"item {item['id']!r} keyterms.terms must not be empty")
    if len(terms) > MAX_KEYTERMS:
        raise RuntimeError(
            f"item {item['id']!r} has more than {MAX_KEYTERMS} keyterms"
        )
    seen = set()
    total_chars = 0
    for entry in terms:
        if isinstance(entry, str):
            term, alternates = entry, []
        elif isinstance(entry, dict):
            term, alternates = entry.get("term"), entry.get("alternates", [])
        else:
            raise RuntimeError(f"item {item['id']!r} has invalid keyterm entry")
        if not isinstance(term, str) or not term.strip():
            raise RuntimeError(f"item {item['id']!r} has an empty keyterm")
        if len(term) > MAX_KEYTERM_CHARS:
            raise RuntimeError(f"item {item['id']!r} keyterm exceeds character limit")
        total_chars += len(term)
        key = term.strip().lower()
        if key in seen:
            raise RuntimeError(f"item {item['id']!r} repeats keyterm {term!r}")
        seen.add(key)
        if not isinstance(alternates, list) or any(
            not isinstance(value, str) or not value.strip() for value in alternates
        ):
            raise RuntimeError(
                f"item {item['id']!r} keyterm alternates must be non-empty strings"
            )
        alternate_seen = set()
        for alternate in alternates:
            if len(alternate) > MAX_KEYTERM_CHARS:
                raise RuntimeError(
                    f"item {item['id']!r} alternate keyterm spelling exceeds character limit"
                )
            total_chars += len(alternate)
            normalized_alternate = alternate.strip().lower()
            if normalized_alternate == key:
                raise RuntimeError(
                    f"item {item['id']!r} repeats a keyterm as its alternate spelling"
                )
            if normalized_alternate in alternate_seen:
                raise RuntimeError(
                    f"item {item['id']!r} repeats an alternate keyterm spelling"
                )
            alternate_seen.add(normalized_alternate)
        if total_chars > MAX_KEYTERMS_TOTAL_CHARS:
            raise RuntimeError(
                f"item {item['id']!r} keyterms total length exceeds "
                f"{MAX_KEYTERMS_TOTAL_CHARS} characters"
            )
        if kind == "distractor" and (
            _reference_contains_term(segments, term)
            or any(_reference_contains_term(segments, alt) for alt in alternates)
        ):
            raise RuntimeError(
                f"item {item['id']!r} is a distractor but reference speaks keyterm {term!r}"
            )


def validate_sources(spec):
    sources = spec.get("sources")
    if not isinstance(sources, list) or not sources:
        raise RuntimeError("acquisition spec must define a non-empty sources list")
    require_review = bool(spec.get("require_reviewed_licenses", False))
    by_id = {}
    for source in sources:
        source_id = source.get("id")
        if not isinstance(source_id, str) or not source_id.strip():
            raise RuntimeError("each source needs a non-empty id")
        if source_id in by_id:
            raise RuntimeError(f"duplicate source id {source_id!r}")
        allowed = source.get("allowed_uses")
        if not isinstance(allowed, list) or not allowed:
            raise RuntimeError(f"source {source_id!r} must list allowed_uses")
        if len(set(allowed)) != len(allowed):
            raise RuntimeError(f"source {source_id!r} repeats an allowed use")
        unknown = [value for value in allowed if value not in ALLOWED_USES]
        if unknown:
            raise RuntimeError(
                f"source {source_id!r} has unknown allowed uses: {unknown}"
            )
        adapter = source.get("adapter")
        if not isinstance(adapter, str) or not adapter:
            raise RuntimeError(f"source {source_id!r} needs an adapter name")
        license_record(source.get("license"), source_id)
        if require_review or "license_review" in source:
            validate_license_review(source)
        by_id[source_id] = source
    return by_id


def validate_item_uses(item, sources_by_id):
    source_id = item.get("source_id")
    if source_id not in sources_by_id:
        raise RuntimeError(
            f"item {item.get('id')!r} references unknown source {source_id!r}"
        )
    allowed = item.get("allowed_uses")
    if allowed is None:
        return
    if len(set(allowed)) != len(allowed):
        raise RuntimeError(f"item {item['id']!r} repeats an allowed use")
    unknown = [value for value in allowed if value not in ALLOWED_USES]
    if unknown:
        raise RuntimeError(
            f"item {item['id']!r} has unknown allowed uses: {unknown}"
        )
    widened = [
        value
        for value in allowed
        if value not in sources_by_id[source_id]["allowed_uses"]
    ]
    if widened:
        raise RuntimeError(
            f"item {item['id']!r} widens source {source_id!r} allowed uses: {widened}"
        )


def validate_targets(targets):
    if not isinstance(targets, list) or not targets:
        raise RuntimeError("targets must be a non-empty list")
    seen = set()
    normalized = []
    for entry in targets:
        if not isinstance(entry, dict):
            raise RuntimeError(f"target entry must be an object: {entry!r}")
        language = entry.get("language")
        category = entry.get("category")
        count = entry.get("target", entry.get("count"))
        if not isinstance(language, str) or not language.strip():
            raise RuntimeError(f"target needs a language: {entry!r}")
        if category not in TARGET_CATEGORIES:
            raise RuntimeError(
                f"target {language!r} has unknown category {category!r}"
            )
        if not isinstance(count, int) or isinstance(count, bool) or count < 0:
            raise RuntimeError(
                f"target {language!r}/{category!r} needs a non-negative count"
            )
        key = (language, category)
        if key in seen:
            raise RuntimeError(f"duplicate target for {language}/{category}")
        seen.add(key)
        normalized.append(
            {"language": language, "category": category, "target": count}
        )
    return normalized


def _resolved_segments(item, data_dir):
    try:
        return reference_segments(item, data_dir)
    except (OSError, KeyError, ValueError, TypeError):
        return item.get("reference", {}).get("segments", []) or []


def _item_languages(item, data_dir=None):
    languages = set(item.get("tags", {}).get("language", []) or [])
    for segment in _resolved_segments(item, data_dir):
        language = segment.get("language")
        if language:
            languages.add(language)
    return languages


def category_matches(item, category, data_dir=None):
    tags = item.get("tags", {}) or {}
    extra = tags.get("extra", {}) or {}
    if category == "read_speech":
        return "read" in (extra.get("speech") or [])
    if category in ("conversation_2", "conversation_3plus"):
        if item.get("origin") != "natural":
            return False
        speakers = item.get("speaker_count") or 0
        if category == "conversation_2":
            return speakers == 2
        return speakers >= 3
    if category in ("short", "medium", "long"):
        return tags.get("length") == category
    if category == "long_over_1h":
        return bool({"over_1h", "over_2h"} & set(extra.get("duration") or []))
    if category == "long_over_2h":
        return "over_2h" in (extra.get("duration") or [])
    if category in ("clean", "noisy", "distant", "speakerphone"):
        if tags.get("noise") == category:
            return True
        return category == "speakerphone" and any(
            "speakerphone" in str(value).lower()
            for value in extra.get("microphone") or []
        )
    if category == "code_switching":
        if item.get("domain") == "mixed":
            return True
        if "code_switching" in (extra.get("speech") or []):
            return True
        segment_languages = {
            segment.get("language")
            for segment in _resolved_segments(item, data_dir)
            if segment.get("language")
        }
        return len(segment_languages) > 1
    if category == "clinical":
        return (
            item.get("domain") in ("therapy", "clinical", "medical")
            or bool(extra.get("clinical"))
        )
    raise RuntimeError(f"unknown target category {category!r}")


def compute_coverage(items, targets, data_dir=None):
    normalized = validate_targets(targets)
    entries = []
    gaps = []
    for target in normalized:
        language = target["language"]
        category = target["category"]
        actual = sum(
            1
            for item in items
            if language in _item_languages(item, data_dir)
            and category_matches(item, category, data_dir)
        )
        gap = max(0, target["target"] - actual)
        entry = {
            "language": language,
            "category": category,
            "target": target["target"],
            "actual": actual,
            "gap": gap,
            "status": "met" if gap == 0 else "gap",
        }
        entries.append(entry)
        if gap:
            gaps.append(
                {
                    "language": language,
                    "category": category,
                    "target": target["target"],
                    "actual": actual,
                    "gap": gap,
                }
            )
    return {"targets": entries, "gaps": gaps}


def write_json_atomic(path, payload):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(path.name + ".tmp")
    temporary.write_text(
        json.dumps(payload, indent=2, ensure_ascii=False) + "\n"
    )
    temporary.replace(path)


def validate_generated_manifest(manifest, data_dir=None):
    ids = set()
    session_splits = {}
    for item in manifest["items"]:
        item_id = item["id"]
        if item_id in ids:
            raise RuntimeError(f"duplicate generated item id {item_id!r}")
        ids.add(item_id)
        session = item["session"]
        split = item["split"]
        if session in session_splits and session_splits[session] != split:
            raise RuntimeError(
                f"session {session!r} appears in both dev and test"
            )
        session_splits[session] = split
        reference = item.get("reference", {})
        placeholder_audio = "placeholder_audio" in (
            (item.get("tags") or {}).get("extra") or {}
        )
        reference_kind = reference.get("kind")
        if reference_kind not in ("human_verified", "model_generated"):
            raise RuntimeError(
                f"item {item_id!r} reference must be human_verified or model_generated"
            )
        if placeholder_audio and reference_kind != "model_generated":
            raise RuntimeError(
                f"item {item_id!r} placeholder audio must use model_generated reference"
            )
        if reference_kind == "model_generated" and not placeholder_audio:
            raise RuntimeError(
                f"item {item_id!r} model_generated reference must be placeholder_audio, not human_verified"
            )
        for key, values in ((item.get("tags") or {}).get("extra") or {}).items():
            if not key.strip() or not values or any(
                not str(value).strip() for value in values
            ):
                raise RuntimeError(
                    f"item {item_id!r} has an invalid extra tag {key!r}"
                )
        segments = _resolved_segments(item, data_dir)
        if not segments:
            raise RuntimeError(f"item {item_id!r} has no reference segments")
        validate_keyterms_item(item, segments)
        if item.get("origin") == "natural" and (item.get("speaker_count") or 0) >= 2:
            speakers = {
                segment.get("speaker")
                for segment in segments
                if segment.get("speaker") is not None
            }
            if len(speakers) < 2:
                raise RuntimeError(
                    f"item {item_id!r} has {item.get('speaker_count')} "
                    "speakers but lacks speaker turns"
                )
        if item.get("domain") in ("therapy", "clinical", "medical"):
            extra = item.get("tags", {}).get("extra", {}) or {}
            sources = {
                value
                for key in ("recording_source", "audio_origin", "consent")
                for value in (extra.get(key) or [])
            }
            if not sources & ALLOWED_THERAPY_SOURCES:
                raise RuntimeError(
                    f"item {item_id!r} therapy-style audio must be synthetic, "
                    "acted, or explicitly permitted"
                )


ADAPTERS = {
    "fleurs": acquire_fleurs,
    "ami": acquire_ami,
    "ami_full": acquire_ami_full,
    "primock": acquire_primock,
    "summe": acquire_summe,
    "aishell4": acquire_aishell4,
    "synthetic_keyterms": acquire_synthetic_keyterms,
}


def build_manifest(spec, data_dir, existing_manifest=None, checkpoint_path=None):
    data_dir = Path(data_dir)
    sources_by_id = validate_sources(spec)
    if "targets" in spec:
        validate_targets(spec["targets"])
    items_by_source = {}
    items = []
    set_existing_manifest(existing_manifest)
    set_checkpoint(checkpoint_path, spec.get("corpus_version"), existing_manifest)
    try:
        for source in spec["sources"]:
            adapter_name = source["adapter"]
            adapter = ADAPTERS.get(adapter_name)
            if adapter is None:
                raise RuntimeError(
                    f"unknown adapter {adapter_name!r} for source {source['id']!r}"
                )
            acquired = adapter(source, data_dir)
            items_by_source[source["id"]] = acquired
            items.extend(acquired)
            print(f"acquired {len(acquired)} item(s) from source {source['id']}")

        for composed in spec.get("composed", []):
            source_id = composed.get("source_id")
            if source_id not in sources_by_id:
                raise RuntimeError(
                    f"composed item {composed.get('id')!r} needs a known source_id"
                )
            item = acquire_composed(
                composed,
                items_by_source.get(source_id, []),
                sources_by_id[source_id],
                data_dir,
            )
            items.append(item)
            print(f"composed {item['id']}")

        for derived in spec.get("derived", []):
            source_id = derived.get("source_id")
            if source_id not in sources_by_id:
                raise RuntimeError(
                    f"derived item {derived.get('id')!r} needs a known source_id"
                )
            item = acquire_derived(
                derived,
                items_by_source.get(source_id, []),
                sources_by_id[source_id],
                data_dir,
            )
            items.append(item)
            print(f"derived {item['id']}")
    finally:
        set_existing_manifest(None)
        set_checkpoint(None, None)

    for item in items:
        validate_item_uses(item, sources_by_id)

    manifest = {
        "schema": 2,
        "version": spec["corpus_version"],
        "sources": {
            source["id"]: {"allowed_uses": list(source["allowed_uses"])}
            for source in spec["sources"]
        },
        "items": items,
    }
    if "coverage" in spec:
        manifest["coverage"] = spec["coverage"]
    if "subsets" in spec:
        manifest["subsets"] = spec["subsets"]
    validate_generated_manifest(manifest, data_dir)
    return manifest


def coverage_report_for(spec, manifest, data_dir):
    targets = spec.get("targets")
    if not targets:
        return None
    report = compute_coverage(manifest["items"], targets, data_dir)
    return {"version": spec["corpus_version"], **report}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--spec", required=True)
    parser.add_argument("--data-dir", required=True)
    parser.add_argument(
        "--verify-only",
        action="store_true",
        help="verify existing manifest files and coverage without downloading",
    )
    args = parser.parse_args()

    repo = Path(__file__).resolve().parents[2]
    spec_path = Path(args.spec)
    spec = json.loads(spec_path.read_text())
    data_dir = Path(args.data_dir).resolve()
    manifest_path = repo / spec["manifest_path"]

    if args.verify_only:
        if not manifest_path.is_file():
            raise RuntimeError(f"manifest {manifest_path} does not exist")
        manifest = json.loads(manifest_path.read_text())
        count = verify_manifest_assets(manifest, data_dir)
        validate_generated_manifest(manifest, data_dir)
        report = coverage_report_for(spec, manifest, data_dir)
        if report is not None and spec.get("coverage_report_path"):
            write_json_atomic(repo / spec["coverage_report_path"], report)
        print(f"verified {count} item(s) in {manifest_path}")
        return

    require_data_dir_outside_repo(data_dir, repo)
    data_dir.mkdir(parents=True, exist_ok=True)
    checkpoint_path = data_dir / f".{spec['corpus_version']}-checkpoint.json"
    existing = None
    if manifest_path.is_file():
        existing = json.loads(manifest_path.read_text())
    elif checkpoint_path.is_file():
        checkpoint = json.loads(checkpoint_path.read_text())
        if checkpoint.get("version") == spec["corpus_version"]:
            existing = checkpoint
            print(f"resuming from checkpoint {checkpoint_path}")
    manifest = build_manifest(
        spec,
        data_dir,
        existing_manifest=existing,
        checkpoint_path=checkpoint_path,
    )
    count = verify_manifest_assets(manifest, data_dir)
    write_manifest(manifest_path, manifest)
    report = coverage_report_for(spec, manifest, data_dir)
    if report is not None and spec.get("coverage_report_path"):
        write_json_atomic(repo / spec["coverage_report_path"], report)
    if checkpoint_path.is_file():
        checkpoint_path.unlink()
    print(f"verified {count} item file set(s)")


if __name__ == "__main__":
    main()

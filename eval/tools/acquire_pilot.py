#!/usr/bin/env python3
"""Acquire an evaluation corpus from pinned, openly licensed sources."""

import argparse
import hashlib
import io
import json
import os
import struct
import subprocess
import tarfile
import urllib.parse
import urllib.request
import wave
from pathlib import Path

USER_AGENT = "sap-asr-eval-pilot/1"

ALLOWED_USES = ("evaluation", "tuning", "training", "speaker_identification")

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


def fetch(url):
    request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    return urllib.request.urlopen(request, timeout=120)


def fetch_bytes(url):
    with fetch(url) as response:
        return response.read()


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
    result["license"] = item["license"]
    result["reference"] = reference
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


def acquire_fleurs(source, data_dir):
    items = []
    license_info = source["license"]
    for config in source["items"]:
        base = f"data/{config['config']}"
        revision = config["revision"]
        tsv_url = (
            f"https://huggingface.co/datasets/google/fleurs/resolve/"
            f"{revision}/{base}/{config['split']}.tsv"
        )
        archive_url = (
            f"https://huggingface.co/datasets/google/fleurs/resolve/"
            f"{revision}/{base}/audio/{config['split']}.tar.gz"
        )
        rows = {}
        for line in fetch_bytes(tsv_url).decode("utf-8").splitlines():
            columns = line.split("\t")
            if len(columns) >= 3:
                rows[columns[1]] = (columns[0], columns[2])

        wanted = config["count"]
        speakers = set()
        acquired = 0
        with fetch(archive_url) as response:
            with tarfile.open(fileobj=response, mode="r|gz") as archive:
                for member in archive:
                    if not member.isfile():
                        continue
                    filename = Path(member.name).name
                    if filename not in rows:
                        continue
                    speaker, text = rows[filename]
                    if speaker in speakers:
                        continue
                    extracted = archive.extractfile(member)
                    if extracted is None:
                        continue
                    _, _, _, audio = transcode_to_pcm16(extracted.read())
                    speakers.add(speaker)
                    acquired += 1
                    item_id = f"fleurs-{config['language']}-{acquired:02}"
                    item = {
                        "id": item_id,
                        "domain": config.get("domain", "misc"),
                        "session": f"fleurs-{config['language']}-{speaker}",
                        "split": config.get("corpus_split", "test"),
                        "source_id": source["id"],
                        "speaker_count": config.get(
                            "speaker_count", source.get("speaker_count")
                        ),
                        "tags": merge_tags(source.get("tags"), config.get("tags")),
                        "audio": {"path": f"audio/{item_id}.wav"},
                        "source": {
                            "description": (
                                f"google/fleurs {config['config']} {config['split']} "
                                f"archive member {filename}; speaker {speaker}; "
                                f"transcoded to mono PCM16; revision {revision}"
                            ),
                            "url": source.get(
                                "url", "https://huggingface.co/datasets/google/fleurs"
                            ),
                        },
                        "license": license_info,
                        "reference": {
                            "kind": "human_verified",
                            "segments": [
                                {"language": config["language"], "text": text}
                            ],
                        },
                    }
                    if config.get("allowed_uses") is not None:
                        item["allowed_uses"] = config["allowed_uses"]
                    variants = [
                        *source.get("variants", []),
                        *config.get("variants", []),
                    ]
                    items.append(
                        write_item(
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
                    )
                    if acquired >= wanted:
                        break
        if acquired < wanted:
            raise RuntimeError(
                f"found {acquired} distinct {config['language']} speakers, need {wanted}"
            )
    return items


def acquire_ami(source, data_dir):
    verify_dataset_revision(source["dataset"], source["revision"])
    license_info = source["license"]
    items = []
    for row_spec in source["items"]:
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


def read_wave(path):
    with wave.open(str(path), "rb") as wav:
        params = (
            wav.getnchannels(),
            wav.getsampwidth(),
            wav.getframerate(),
        )
        frames = wav.readframes(wav.getnframes())
    return params, frames


def acquire_composed(spec, source_items, source, data_dir):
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
    sequence = chosen * int(spec.get("repeat", 1))

    params = None
    pieces = []
    silence = b""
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
        pieces.append(frames)
    media = b"".join(pieces)

    buffer = io.BytesIO()
    with wave.open(buffer, "wb") as wav:
        wav.setnchannels(params[0])
        wav.setsampwidth(params[1])
        wav.setframerate(params[2])
        wav.writeframes(media)

    item_id = spec["id"]
    source_ids = [item["id"] for item in sequence]
    license_info = source["license"]
    item = {
        "id": item_id,
        "domain": spec.get("domain", "mixed"),
        "session": spec["session"],
        "split": spec.get("corpus_split", "test"),
        "origin": "composed",
        "source_id": source["id"],
        "speaker_count": spec.get(
            "speaker_count", source.get("speaker_count")
        ),
        "tags": merge_tags(source.get("tags"), spec.get("tags")),
        "audio": {"path": f"audio/{item_id}.wav"},
        "source": {
            "description": "composed from " + ", ".join(source_ids),
            "url": source.get(
                "url", "https://huggingface.co/datasets/google/fleurs"
            ),
        },
        "license": {
            "spdx": license_info["spdx"],
            "url": license_info["url"],
            "attribution": license_info["attribution"],
        },
        "reference": {
            "kind": "human_verified",
            "segments": [
                segment
                for item in sequence
                for segment in reference_segments(item, data_dir)
            ],
        },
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


def validate_sources(spec):
    sources = spec.get("sources")
    if not isinstance(sources, list) or not sources:
        raise RuntimeError("acquisition spec must define a non-empty sources list")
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
        if not isinstance(source.get("license"), dict):
            raise RuntimeError(f"source {source_id!r} needs a license record")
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


ADAPTERS = {
    "fleurs": acquire_fleurs,
    "ami": acquire_ami,
}


def build_manifest(spec, data_dir):
    data_dir = Path(data_dir)
    sources_by_id = validate_sources(spec)
    items_by_source = {}
    items = []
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
    return manifest


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--spec", required=True)
    parser.add_argument("--data-dir", required=True)
    args = parser.parse_args()

    repo = Path(__file__).resolve().parents[2]
    spec_path = Path(args.spec)
    spec = json.loads(spec_path.read_text())
    data_dir = Path(args.data_dir).resolve()
    data_dir.mkdir(parents=True, exist_ok=True)

    manifest = build_manifest(spec, data_dir)
    manifest_path = repo / spec["manifest_path"]
    write_manifest(manifest_path, manifest)


if __name__ == "__main__":
    main()

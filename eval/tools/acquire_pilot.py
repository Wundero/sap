#!/usr/bin/env python3
"""Acquire a small pilot corpus from pinned openly licensed sources."""

import argparse
import hashlib
import io
import json
import struct
import tarfile
import urllib.parse
import urllib.request
import wave
from pathlib import Path

USER_AGENT = "sap-asr-eval-pilot/1"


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


def write_item(data_dir, audio_bytes, item):
    path = data_dir / item["audio"]["path"]
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(audio_bytes)
    return {
        "id": item["id"],
        "domain": item["domain"],
        "session": item["session"],
        "split": item["split"],
        "access": "public",
        "origin": item.get("origin", "natural"),
        "audio": {
            "path": item["audio"]["path"],
            "sha256": sha256(audio_bytes),
        },
        "source": item["source"],
        "license": item["license"],
        "reference": item["reference"],
    }


def acquire_fleurs(source, license_info, data_dir):
    base = f"data/{source['config']}"
    revision = source["revision"]
    tsv_url = (
        f"https://huggingface.co/datasets/google/fleurs/resolve/"
        f"{revision}/{base}/{source['split']}.tsv"
    )
    archive_url = (
        f"https://huggingface.co/datasets/google/fleurs/resolve/"
        f"{revision}/{base}/audio/{source['split']}.tar.gz"
    )
    rows = {}
    for line in fetch_bytes(tsv_url).decode("utf-8").splitlines():
        columns = line.split("\t")
        if len(columns) >= 3:
            rows[columns[1]] = (columns[0], columns[2])

    wanted = source["count"]
    speakers = set()
    items = []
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
                index = len(items) + 1
                item_id = f"fleurs-{source['language']}-{index:02}"
                item = {
                    "id": item_id,
                    "domain": "misc",
                    "session": f"fleurs-{source['language']}-{speaker}",
                    "split": "test",
                    "audio": {"path": f"audio/{item_id}.wav"},
                    "source": {
                        "description": (
                            f"google/fleurs {source['config']} {source['split']} "
                            f"archive member {filename}; speaker {speaker}; "
                            f"transcoded to mono PCM16; revision {revision}"
                        ),
                        "url": "https://huggingface.co/datasets/google/fleurs",
                    },
                    "license": license_info,
                    "reference": {
                        "kind": "human_verified",
                        "segments": [
                            {"language": source["language"], "text": text}
                        ],
                    },
                }
                items.append(write_item(data_dir, audio, item))
                if len(items) >= wanted:
                    break
    if len(items) < wanted:
        raise RuntimeError(
            f"found {len(items)} distinct {source['language']} speakers, need {wanted}"
        )
    return items


def acquire_ami_row(row_spec, configuration, license_info, data_dir):
    query = urllib.parse.urlencode(
        {
            "dataset": configuration["dataset"],
            "config": configuration["config"],
            "split": configuration["split"],
            "offset": row_spec["offset"],
            "length": 1,
            "revision": configuration["revision"],
        }
    )
    payload = json.loads(
        fetch_bytes(f"https://datasets-server.huggingface.co/rows?{query}")
    )
    row = payload["rows"][0]["row"]
    audio = row["audio"]
    audio_url = audio[0]["src"] if isinstance(audio, list) else audio["src"]
    require_pinned_audio_url(audio_url, configuration["revision"])
    _, _, _, media = transcode_to_pcm16(fetch_bytes(audio_url))
    item_id = row_spec["id"]
    item = {
        "id": item_id,
        "domain": "meetings",
        "session": f"ami-{row['meeting_id']}",
        "split": "test",
        "audio": {"path": f"audio/{item_id}.wav"},
        "source": {
            "description": (
                f"{configuration['dataset']} {configuration['config']} "
                f"{configuration['split']} row {row_spec['offset']}; "
                f"meeting {row['meeting_id']}; speaker {row.get('speaker_id')}; "
                f"transcoded to mono PCM16; revision {configuration['revision']}"
            ),
            "url": "https://huggingface.co/datasets/edinburghcstr/ami",
        },
        "license": license_info,
        "reference": {
            "kind": "human_verified",
            "segments": [{"language": "en", "text": row["text"]}],
        },
    }
    return write_item(data_dir, media, item)


def read_wave(path):
    with wave.open(str(path), "rb") as wav:
        params = (
            wav.getnchannels(),
            wav.getsampwidth(),
            wav.getframerate(),
        )
        frames = wav.readframes(wav.getnframes())
    return params, frames


def acquire_composed(spec, fleurs_items, license_info, data_dir):
    chosen = []
    for language in spec["languages"]:
        match = next(
            (
                item
                for item in fleurs_items
                if item["reference"]["segments"][0]["language"] == language
            ),
            None,
        )
        if match is None:
            raise RuntimeError(f"no FLEURS item available for {language}")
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
    item = {
        "id": item_id,
        "domain": spec.get("domain", "mixed"),
        "session": spec["session"],
        "split": "test",
        "origin": "composed",
        "audio": {"path": f"audio/{item_id}.wav"},
        "source": {
            "description": "composed from " + ", ".join(source_ids),
            "url": "https://huggingface.co/datasets/google/fleurs",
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
                for segment in item["reference"]["segments"]
            ],
        },
    }
    return write_item(data_dir, buffer.getvalue(), item)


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

    if spec.get("ami_rows"):
        configuration = spec["ami"]
        verify_dataset_revision(
            configuration["dataset"], configuration["revision"]
        )

    items = []
    fleurs_items = []
    for source in spec["fleurs"]:
        acquired = acquire_fleurs(
            source, spec["licenses"]["fleurs"], data_dir
        )
        fleurs_items.extend(acquired)
        items.extend(acquired)
        print(f"acquired {len(acquired)} FLEURS {source['language']} clips")

    for row_spec in spec["ami_rows"]:
        item = acquire_ami_row(
            row_spec, spec["ami"], spec["licenses"]["ami"], data_dir
        )
        items.append(item)
        print(f"acquired AMI row {row_spec['offset']} as {item['id']}")

    for composed in spec.get("composed", []):
        item = acquire_composed(
            composed, fleurs_items, spec["licenses"]["fleurs"], data_dir
        )
        items.append(item)
        print(f"composed {item['id']}")

    manifest = {
        "schema": 1,
        "version": spec["corpus_version"],
        "items": items,
    }
    if "coverage" in spec:
        manifest["coverage"] = spec["coverage"]
    manifest_path = repo / spec["manifest_path"]
    write_manifest(manifest_path, manifest)


if __name__ == "__main__":
    main()

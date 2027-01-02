#!/usr/bin/env python3
"""Pick and download a small, repeatable YODAS v3 sample from Hugging Face.

`plan` reads caption metadata and chooses recordings that contain enough speech. It needs
pyarrow. `fetch` streams the audio shards and keeps only those recordings; it uses the
standard library alone, so it runs on a fresh machine. Nothing here needs a Hugging Face
account. See docs/gpu-benchmark.md.
"""

import argparse
import hashlib
import http.client
import io
import json
import re
import sys
import tarfile
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SPEC = ROOT / "eval/acquisition/training-v1.json"
BLOCKLIST = ROOT / "eval/acquisition/training-blocklist.json"
SOURCE = "yodas3"
HUB = "https://huggingface.co"
COLUMNS = ["id", "transcript", "length", "audio_bitrate"]
# `sap gpu-bench` holds every recording in memory at about 115 MB per hour.
MAX_HOURS = 40
MIN_SECONDS, MAX_SECONDS = 60, 3600
# Ordinary speech is several hundred characters a minute. Music and silence are far below.
MIN_CHARACTERS_PER_MINUTE = 150
MAX_SHARDS = 20
ATTEMPTS = 5
# Zeros that may follow the last tar entry.
END_PADDING = 64 * 1024
NETWORK_ERRORS = (OSError, http.client.HTTPException, tarfile.ReadError)


class SampleError(Exception):
    """A problem with a message meant for the person running the script."""


def load_source(spec_path=SPEC):
    """Returns the pinned source if its licence and allowed uses permit evaluation."""
    spec = json.loads(Path(spec_path).read_text())
    source = next((item for item in spec["sources"] if item["id"] == SOURCE), None)
    if source is None:
        raise SampleError(f"{spec_path} has no {SOURCE} source")
    if source["license_review"]["status"] != "approved":
        raise SampleError(f"{SOURCE} has not passed licence review")
    if "evaluation" not in source["allowed_uses"]:
        raise SampleError(f"{SOURCE} is not allowed for evaluation")
    return source


def load_blocklist(path=BLOCKLIST):
    """Returns every blocked identifier."""
    return {value for values in json.loads(Path(path).read_text()).values() for value in values}


def shard_url(dataset, revision, language, kind, shard):
    """Returns the pinned download address of one shard."""
    extension = {"audio": "tar", "metadata": "parquet"}[kind]
    return f"{HUB}/datasets/{dataset}/resolve/{revision}/data/{language}/{kind}/{shard}.{extension}"


def open_url(url):
    """Opens a URL. Redirects, including a renamed dataset, are followed."""
    request = urllib.request.Request(url, headers={"User-Agent": "sap-bench"})
    return urllib.request.urlopen(request, timeout=60)


def retry(action, label, pause=time.sleep):
    """Retries network failures, but not a missing or forbidden file."""
    for attempt in range(1, ATTEMPTS + 1):
        try:
            return action()
        except NETWORK_ERRORS as error:
            permanent = isinstance(error, urllib.error.HTTPError) and error.code in (401, 403, 404)
            if permanent or attempt == ATTEMPTS:
                raise SampleError(f"{label}: {error}") from error
            print(f"{label}: {error}; trying again", file=sys.stderr)
            pause(5 * 2 ** (attempt - 1))


def read_metadata(url):
    """Downloads one metadata shard and returns its rows."""
    try:
        import pyarrow.parquet
    except ImportError:
        raise SampleError("pyarrow is required: python3 -m pip install pyarrow") from None

    def download():
        with open_url(url) as response:
            return response.read()

    table = pyarrow.parquet.read_table(io.BytesIO(retry(download, url)), columns=COLUMNS)
    return table.to_pylist()


def has_speech(row):
    """Returns whether the captions hold enough words, ignoring markers such as [Music]."""
    try:
        text = " ".join(segment["text"] for segment in json.loads(row["transcript"]))
    except (TypeError, ValueError, KeyError):
        return False
    characters = len(re.sub(r"\[[^\]]*\]|\s", "", text))
    return characters / (row["length"] / 60) >= MIN_CHARACTERS_PER_MINUTE


def make_plan(source, language, hours, blocked, read=read_metadata):
    """Chooses recordings in dataset order, so the same arguments give the same sample."""
    if not re.fullmatch(r"[a-z]{2,3}(-[A-Za-z]+)?", language):
        raise SampleError(f"{language!r} is not a language folder")
    if not 0 < hours <= MAX_HOURS:
        raise SampleError(f"hours must be above 0 and at most {MAX_HOURS}")
    dataset, revision = source["dataset"], source["revision"]
    shards, seconds, size = {}, 0.0, 0
    for index in range(MAX_SHARDS):
        shard = f"{index:04d}"
        for row in read(shard_url(dataset, revision, language, "metadata", shard)):
            length = row["length"] or 0
            if (
                not MIN_SECONDS <= length <= MAX_SECONDS
                or not re.fullmatch(r"[0-9a-f]{32}", row["id"])
                or row["id"] in blocked
                or not has_speech(row)
            ):
                continue
            shards.setdefault(shard, []).append(row["id"])
            seconds += length
            size += int(length * (row["audio_bitrate"] or 0) * 125)
            if seconds >= hours * 3600:
                return {
                    "dataset": dataset,
                    "revision": revision,
                    "language": language,
                    "license": source["license"],
                    "seconds": round(seconds, 1),
                    "estimated_bytes": size,
                    "shards": shards,
                }
    raise SampleError(f"found only {seconds / 3600:.1f} usable hours in {MAX_SHARDS} shards")


def extract(stream, wanted, destination, checksums):
    """Saves the wanted recordings from a tar stream and stops after the last one.

    Each complete recording moves from `wanted` to `checksums`, so that a retry skips it.
    """
    with tarfile.open(fileobj=stream, mode="r|") as archive:
        for member in archive:
            name = Path(member.name).name
            key = name.removesuffix(".webm")
            if not member.isfile() or key == name or key not in wanted:
                continue
            digest = hashlib.sha256()
            partial = destination / f"{key}.part"
            remaining = member.size
            with archive.extractfile(member) as content, partial.open("wb") as output:
                while block := content.read(1024 * 1024):
                    digest.update(block)
                    output.write(block)
                    remaining -= len(block)
            if remaining:
                raise tarfile.ReadError(f"{name} is incomplete")
            # Only names that match a planned identifier reach the file system.
            partial.rename(destination / f"{key}.webm")
            wanted.remove(key)
            checksums[key] = digest.hexdigest()
            if not wanted:
                return
    # A connection lost between two recordings looks like the end of the archive.
    if (stream.length or 0) > END_PADDING:
        raise tarfile.ReadError("the download ended early")


def fetch(plan, destination, pause=time.sleep):
    """Downloads every planned recording and returns the plan with SHA-256 checksums."""
    destination.mkdir(parents=True, exist_ok=True)
    checksums = {}
    for shard, names in plan["shards"].items():
        wanted = set(names)
        url = shard_url(plan["dataset"], plan["revision"], plan["language"], "audio", shard)

        def download(url=url, wanted=wanted):
            with open_url(url) as stream:
                extract(stream, wanted, destination, checksums)

        try:
            retry(download, url, pause)
        finally:
            for leftover in destination.glob("*.part"):
                leftover.unlink()
        if wanted:
            raise SampleError(f"{url} has no audio for {len(wanted)} planned recordings")
    return {**plan, "sha256": dict(sorted(checksums.items()))}


def describe(plan):
    """Summarises a plan in one line."""
    count = sum(len(names) for names in plan["shards"].values())
    return (
        f"{count} {plan['language']} recordings, {plan['seconds'] / 3600:.1f} h, about "
        f"{plan['estimated_bytes'] / 1e6:.0f} MB kept from {len(plan['shards'])} shard(s)"
    )


def main(argv=None):
    """Runs the command line."""
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", maxsplit=1)[0])
    commands = parser.add_subparsers(dest="command", required=True)
    plan = commands.add_parser("plan", help="choose recordings; downloads metadata only")
    plan.add_argument("--language", required=True, help="caption language, such as en, fr or es")
    plan.add_argument("--hours", type=float, default=1)
    plan.add_argument("--output", required=True, type=Path)
    get = commands.add_parser("fetch", help="download the recordings in a plan")
    get.add_argument("--plan", required=True, type=Path)
    get.add_argument("--dest", required=True, type=Path)
    get.add_argument("--record", type=Path, help="save the plan with checksums here")
    args = parser.parse_args(argv)
    try:
        if args.command == "plan":
            chosen = make_plan(load_source(), args.language, args.hours, load_blocklist())
            args.output.write_text(json.dumps(chosen, indent=2) + "\n")
            print(describe(chosen))
        else:
            started = time.monotonic()
            record = fetch(json.loads(args.plan.read_text()), args.dest)
            if args.record:
                args.record.write_text(json.dumps(record, indent=2) + "\n")
            print(f"{describe(record)}, downloaded in {time.monotonic() - started:.0f} s")
    except SampleError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())

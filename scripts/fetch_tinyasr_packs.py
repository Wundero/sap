#!/usr/bin/env python3
"""Fetch only the configured Apache-2.0 tinyasr model packs with checksum verification."""

import argparse
import gzip
import hashlib
import io
import json
import os
import sys
import tarfile
import tempfile
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_MANIFEST = ROOT / "config" / "tinyasr-models.json"
DEFAULT_DEST = ROOT / "docker" / "models" / "tinyasr"


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def read_download(url: str, expected_size: int) -> bytes:
    with urllib.request.urlopen(url, timeout=60) as response:
        data = response.read()
    if len(data) != expected_size:
        raise ValueError(f"size mismatch: expected {expected_size}, got {len(data)}")
    return data


def materialize(entry: dict, dest: Path, label: str) -> Path:
    compressed = read_download(entry["url"], entry["size_bytes"])
    actual = sha256(compressed)
    if actual != entry["sha256"]:
        raise ValueError(
            f"{label}: archive checksum mismatch: expected {entry['sha256']}, got {actual}"
        )
    try:
        raw = gzip.decompress(compressed)
    except OSError as exc:
        raise ValueError(f"{label}: invalid gzip archive: {exc}") from exc
    if len(raw) != entry["runtime_size_bytes"]:
        raise ValueError(
            f"{label}: uncompressed size mismatch: expected "
            f"{entry['runtime_size_bytes']}, got {len(raw)}"
        )
    actual = sha256(raw)
    if actual != entry["runtime_sha256"]:
        raise ValueError(
            f"{label}: uncompressed checksum mismatch: expected "
            f"{entry['runtime_sha256']}, got {actual}"
        )
    filename = entry.get("file") or entry["name"]
    dest.mkdir(parents=True, exist_ok=True)
    destination = dest / filename
    fd, temporary = tempfile.mkstemp(prefix=f".{filename}.", dir=dest)
    try:
        with os.fdopen(fd, "wb") as output:
            output.write(raw)
        os.replace(temporary, destination)
    except BaseException:
        try:
            os.unlink(temporary)
        except FileNotFoundError:
            pass
        raise
    return destination


def write_archive(archive: Path, files: list[Path]) -> str:
    archive.parent.mkdir(parents=True, exist_ok=True)
    fd, temporary = tempfile.mkstemp(prefix=f".{archive.name}.", dir=archive.parent)
    os.close(fd)
    try:
        with tarfile.open(temporary, "w:") as output:
            for path in sorted(files, key=lambda item: item.name):
                data = path.read_bytes()
                info = tarfile.TarInfo(name=path.name)
                info.size = len(data)
                info.mode = 0o644
                info.mtime = 0
                info.uid = 0
                info.gid = 0
                info.uname = ""
                info.gname = ""
                output.addfile(info, io.BytesIO(data))
        data = Path(temporary).read_bytes()
        os.replace(temporary, archive)
    except BaseException:
        try:
            os.unlink(temporary)
        except FileNotFoundError:
            pass
        raise
    return sha256(data)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--manifest", type=Path, default=DEFAULT_MANIFEST)
    parser.add_argument("--dest", type=Path, default=DEFAULT_DEST)
    parser.add_argument(
        "--packs",
        default=os.environ.get("TINYASR_PACKS", ""),
        help="comma-separated pack ids; defaults to TINYASR_PACKS",
    )
    parser.add_argument("--archive", type=Path, help="write a deterministic tar of fetched files")
    args = parser.parse_args(argv)

    packs = [item.strip() for item in args.packs.split(",") if item.strip()]
    if not packs:
        print("tinyasr: no packs configured; skipping download")
        return 0

    catalog = json.loads(args.manifest.read_text(encoding="utf-8"))
    by_id = {pack["id"]: pack for pack in catalog["packs"]}
    unknown = [pack for pack in packs if pack not in by_id]
    if unknown:
        valid = ", ".join(sorted(by_id))
        raise SystemExit(f"unknown tinyasr pack(s): {', '.join(unknown)}; valid packs: {valid}")

    selected_packs = []
    for pack in packs:
        if pack not in selected_packs:
            selected_packs.append(pack)

    files: list[Path] = []
    try:
        for shared in catalog.get("shared", []):
            label = shared["name"]
            files.append(materialize(shared, args.dest, label))
        for pack_id in selected_packs:
            entry = dict(by_id[pack_id])
            entry["file"] = by_id[pack_id]["file"]
            files.append(materialize(entry, args.dest, pack_id))
    except (OSError, ValueError, KeyError) as exc:
        raise SystemExit(f"tinyasr fetch failed: {exc}") from exc

    if args.archive:
        try:
            digest = write_archive(args.archive, files)
        except OSError as exc:
            raise SystemExit(f"tinyasr archive failed: {exc}") from exc
        print(f"tinyasr archive: {args.archive} sha256={digest}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

#!/usr/bin/env python3
"""Fetch only the configured Apache-2.0 tinyasr model packs with checksum verification."""

import argparse
import gzip
import hashlib
import io
import json
import os
import re
import sys
import tarfile
import tempfile
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_MANIFEST = ROOT / "config" / "tinyasr-models.json"
DEFAULT_DEST = ROOT / "docker" / "models" / "tinyasr"
CHUNK_SIZE = 64 * 1024
MAX_MANIFEST_BYTES = 1_000_000
SAFE_COMPONENT = re.compile(r"^[A-Za-z0-9._+-]{1,128}$")


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def validate_component(value: object, label: str) -> str:
    if (
        not isinstance(value, str)
        or value in (".", "..")
        or not SAFE_COMPONENT.fullmatch(value)
    ):
        raise ValueError(f"{label} must be a single safe path component, got {value!r}")
    return value


def validate_digest(value: object, label: str) -> str:
    if not isinstance(value, str) or not re.fullmatch(r"[0-9a-f]{64}", value):
        raise ValueError(f"{label} must be 64 lowercase hexadecimal characters")
    return value


def validate_size(value: object, label: str) -> int:
    if not isinstance(value, int) or isinstance(value, bool) or value <= 0:
        raise ValueError(f"{label} must be a positive integer")
    return value


def validate_entry(entry: dict, label: str, pack: bool) -> None:
    if pack:
        validate_component(entry.get("id"), f"{label}.id")
        filename = validate_component(entry.get("file"), f"{label}.file")
        if not filename.endswith(".tzf"):
            raise ValueError(f"{label}.file must end in .tzf")
        archive = validate_component(entry.get("archive"), f"{label}.archive")
        if not archive.endswith(".tzf.gz"):
            raise ValueError(f"{label}.archive must end in .tzf.gz")
        languages = entry.get("languages")
        if not isinstance(languages, list) or not languages or not all(
            isinstance(code, str) and code.strip() for code in languages
        ):
            raise ValueError(f"{label}.languages must be a non-empty list of codes")
    else:
        name = validate_component(entry.get("name"), f"{label}.name")
        if not name.endswith((".onnx", ".tpar", ".bin")):
            raise ValueError(f"{label}.name must end in .onnx, .tpar, or .bin")
        validate_component(entry.get("archive"), f"{label}.archive")
    url = entry.get("url")
    if not isinstance(url, str) or not url.strip():
        raise ValueError(f"{label}.url must be a non-empty string")
    validate_digest(entry.get("sha256"), f"{label}.sha256")
    validate_digest(entry.get("runtime_sha256"), f"{label}.runtime_sha256")
    validate_size(entry.get("size_bytes"), f"{label}.size_bytes")
    validate_size(entry.get("runtime_size_bytes"), f"{label}.runtime_size_bytes")


def load_catalog(path: Path) -> dict:
    if not path.is_file():
        raise ValueError(f"manifest {path} is not a regular file")
    with path.open("rb") as source:
        data = source.read(MAX_MANIFEST_BYTES + 1)
    if len(data) > MAX_MANIFEST_BYTES:
        raise ValueError(f"manifest {path} exceeds {MAX_MANIFEST_BYTES} bytes")
    try:
        catalog = json.loads(data.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise ValueError(f"invalid manifest JSON: {exc}") from exc
    if not isinstance(catalog, dict):
        raise ValueError("manifest must be a JSON object")
    packs = catalog.get("packs")
    shared = catalog.get("shared")
    if not isinstance(packs, list) or not packs or not isinstance(shared, list):
        raise ValueError("manifest must contain packs and shared lists")
    for index, entry in enumerate(shared):
        if not isinstance(entry, dict):
            raise ValueError(f"shared[{index}] must be an object")
        validate_entry(entry, f"shared[{index}]", pack=False)
    for index, entry in enumerate(packs):
        if not isinstance(entry, dict):
            raise ValueError(f"packs[{index}] must be an object")
        validate_entry(entry, f"packs[{index}]", pack=True)
    return catalog


def read_download(url: str, expected_size: int) -> bytes:
    if expected_size <= 0:
        raise ValueError(f"invalid declared size {expected_size}")
    with urllib.request.urlopen(url, timeout=60) as response:
        data = bytearray()
        while len(data) <= expected_size:
            remaining = expected_size + 1 - len(data)
            chunk = response.read(min(CHUNK_SIZE, remaining))
            if not chunk:
                break
            data.extend(chunk)
            if len(data) > expected_size:
                raise ValueError(
                    f"download exceeded declared size of {expected_size} bytes"
                )
    if len(data) != expected_size:
        raise ValueError(f"size mismatch: expected {expected_size}, got {len(data)}")
    return bytes(data)


def materialize(entry: dict, dest: Path, label: str) -> Path:
    filename = validate_component(entry.get("file") or entry.get("name"), f"{label}.file")
    expected_runtime_size = validate_size(
        entry.get("runtime_size_bytes"), f"{label}.runtime_size_bytes"
    )
    compressed = read_download(entry["url"], entry["size_bytes"])
    actual = sha256(compressed)
    if actual != entry["sha256"]:
        raise ValueError(
            f"{label}: archive checksum mismatch: expected {entry['sha256']}, got {actual}"
        )
    dest.mkdir(parents=True, exist_ok=True)
    destination = dest / filename
    fd, temporary = tempfile.mkstemp(prefix=f".{filename}.", dir=dest)
    try:
        total = 0
        hasher = hashlib.sha256()
        with os.fdopen(fd, "wb") as output:
            try:
                stream = gzip.GzipFile(fileobj=io.BytesIO(compressed))
            except OSError as exc:
                raise ValueError(f"{label}: invalid gzip archive: {exc}") from exc
            with stream:
                while total <= expected_runtime_size:
                    chunk = stream.read(
                        min(CHUNK_SIZE, expected_runtime_size + 1 - total)
                    )
                    if not chunk:
                        break
                    total += len(chunk)
                    if total > expected_runtime_size:
                        raise ValueError(
                            f"{label}: uncompressed size exceeded declared "
                            f"{expected_runtime_size} bytes"
                        )
                    hasher.update(chunk)
                    output.write(chunk)
        if total != expected_runtime_size:
            raise ValueError(
                f"{label}: uncompressed size mismatch: expected "
                f"{expected_runtime_size}, got {total}"
            )
        actual = hasher.hexdigest()
        if actual != entry["runtime_sha256"]:
            raise ValueError(
                f"{label}: uncompressed checksum mismatch: expected "
                f"{entry['runtime_sha256']}, got {actual}"
            )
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
                validate_component(path.name, "archive entry")
                size = path.stat().st_size
                info = tarfile.TarInfo(name=path.name)
                info.size = size
                info.mode = 0o644
                info.mtime = 0
                info.uid = 0
                info.gid = 0
                info.uname = ""
                info.gname = ""
                with path.open("rb") as source:
                    output.addfile(info, source)
        hasher = hashlib.sha256()
        with Path(temporary).open("rb") as source:
            while chunk := source.read(CHUNK_SIZE):
                hasher.update(chunk)
        digest = hasher.hexdigest()
        os.replace(temporary, archive)
    except BaseException:
        try:
            os.unlink(temporary)
        except FileNotFoundError:
            pass
        raise
    return digest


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

    try:
        catalog = load_catalog(args.manifest)
    except (OSError, ValueError) as exc:
        raise SystemExit(f"tinyasr manifest failed: {exc}") from exc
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
            files.append(materialize(shared, args.dest, shared["name"]))
        for pack_id in selected_packs:
            files.append(materialize(by_id[pack_id], args.dest, pack_id))
    except (OSError, ValueError, KeyError, gzip.BadGzipFile, EOFError) as exc:
        raise SystemExit(f"tinyasr fetch failed: {exc}") from exc

    if args.archive:
        try:
            digest = write_archive(args.archive, files)
        except (OSError, ValueError) as exc:
            raise SystemExit(f"tinyasr archive failed: {exc}") from exc
        print(f"tinyasr archive: {args.archive} sha256={digest}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

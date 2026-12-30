import gzip
import hashlib
import io
import json
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import fetch_tinyasr_packs as fetch


def write_fixture(root: Path, files: dict[str, bytes]):
    catalog = {
        "schema": 1,
        "source": {
            "repository": "https://example.test/tinyasr",
            "commit": "abc",
            "license": "Apache-2.0",
            "license_url": "https://example.test/LICENSE",
            "attribution": "test",
        },
        "aliases": {},
        "shared": [],
        "packs": [],
    }
    for name, raw in files.items():
        gz = gzip.compress(raw)
        source = root / f"{name}.gz"
        source.write_bytes(gz)
        entry = {
            "id": name,
            "file": f"{name}.tzf",
            "archive": f"{name}.tzf.gz",
            "url": source.as_uri(),
            "languages": [name],
            "sha256": hashlib.sha256(gz).hexdigest(),
            "size_bytes": len(gz),
            "runtime_sha256": hashlib.sha256(raw).hexdigest(),
            "runtime_size_bytes": len(raw),
        }
        if name == "vad":
            entry = {
                "name": "silero_vad.onnx",
                "archive": "silero_vad.onnx.gz",
                "url": source.as_uri(),
                "sha256": entry["sha256"],
                "size_bytes": entry["size_bytes"],
                "runtime_sha256": entry["runtime_sha256"],
                "runtime_size_bytes": entry["runtime_size_bytes"],
            }
            catalog["shared"].append(entry)
        else:
            catalog["packs"].append(entry)
    manifest = root / "models.json"
    manifest.write_text(json.dumps(catalog), encoding="utf-8")
    return manifest


class FetchTinyAsrPacksTests(unittest.TestCase):
    def test_empty_selection_downloads_nothing(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            manifest = write_fixture(root, {"vad": b"vad", "kk": b"kk"})
            dest = root / "dest"
            result = fetch.main(["--manifest", str(manifest), "--packs", "", "--dest", str(dest)])
            self.assertEqual(result, 0)
            self.assertFalse(dest.exists())

    def test_unknown_pack_fails_listing_valid_ids(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            manifest = write_fixture(root, {"vad": b"vad", "kk": b"kk"})
            dest = root / "dest"
            with self.assertRaises(SystemExit) as caught:
                fetch.main(["--manifest", str(manifest), "--packs", "nope", "--dest", str(dest)])
            self.assertIn("kk", str(caught.exception))

    def test_downloads_only_selected_pack_and_shared_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            manifest = write_fixture(root, {"vad": b"vad", "kk": b"kk", "tr": b"tr"})
            dest = root / "dest"
            self.assertEqual(
                fetch.main(["--manifest", str(manifest), "--packs", "kk", "--dest", str(dest)]), 0
            )
            self.assertEqual((dest / "kk.tzf").read_bytes(), b"kk")
            self.assertEqual((dest / "silero_vad.onnx").read_bytes(), b"vad")
            self.assertFalse((dest / "tr.tzf").exists())

    def test_checksum_mismatch_leaves_no_partial_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            manifest = write_fixture(root, {"vad": b"vad", "kk": b"kk"})
            data = json.loads(manifest.read_text(encoding="utf-8"))
            data["packs"][0]["runtime_sha256"] = "0" * 64
            manifest.write_text(json.dumps(data), encoding="utf-8")
            dest = root / "dest"
            with self.assertRaises(SystemExit):
                fetch.main(["--manifest", str(manifest), "--packs", "kk", "--dest", str(dest)])
            self.assertFalse((dest / "kk.tzf").exists())

    def test_archive_is_deterministic_and_contains_only_selected_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            manifest = write_fixture(root, {"vad": b"vad", "kk": b"kk", "tr": b"tr"})
            dest = root / "dest"
            first = root / "one.tar"
            second = root / "two.tar"
            fetch.main(
                [
                    "--manifest",
                    str(manifest),
                    "--packs",
                    "kk",
                    "--dest",
                    str(dest),
                    "--archive",
                    str(first),
                ]
            )
            fetch.main(
                [
                    "--manifest",
                    str(manifest),
                    "--packs",
                    "kk",
                    "--dest",
                    str(dest),
                    "--archive",
                    str(second),
                ]
            )
            self.assertEqual(first.read_bytes(), second.read_bytes())
            with tarfile.open(first, "r:") as archive:
                names = archive.getnames()
            self.assertEqual(names, ["kk.tzf", "silero_vad.onnx"])


if __name__ == "__main__":
    unittest.main()

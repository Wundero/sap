import contextlib
import functools
import http.server
import io
import json
import sys
import tarfile
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).parent))
import hf_audio  # noqa: E402

SOURCE = {
    "dataset": "espnet/yodas3",
    "revision": "f" * 40,
    "license": {"spdx": "CC-BY-3.0"},
}


def name(number):
    return f"{number:032x}"


def row(number, text="word " * 200, length=120.0, **extra):
    transcript = json.dumps([{"start": 0, "duration": 1, "text": text}])
    return {
        "id": name(number),
        "transcript": transcript,
        "length": length,
        "audio_bitrate": 100.0,
        **extra,
    }


def tar_bytes(numbers, prefix="./"):
    output = io.BytesIO()
    with tarfile.open(fileobj=output, mode="w") as archive:
        for number in numbers:
            content = f"audio {number} ".encode() * 5000
            entry = tarfile.TarInfo(f"{prefix}{name(number)}.webm")
            entry.size = len(content)
            archive.addfile(entry, io.BytesIO(content))
    return output.getvalue()


class PlanTest(unittest.TestCase):
    def plan(self, rows, hours=0.05, blocked=frozenset()):
        return hf_audio.make_plan(SOURCE, "en", hours, blocked, read=lambda _url: rows)

    def test_skips_recordings_that_would_break_or_skew_a_run(self):
        rows = [
            row(1, text="[Music] " * 500),
            row(2, length=10.0),
            row(3, length=9000.0),
            row(4, transcript=None),
            row(5),
            row(6),
            row(7, id="../../etc/passwd"),
            row(8),
            row(9),
        ]
        plan = self.plan(rows, blocked={name(5)})
        self.assertEqual(plan["shards"], {"0000": [name(6), name(8)]})
        self.assertEqual(plan["seconds"], 240.0)
        self.assertEqual(plan["estimated_bytes"], 3_000_000)

    def test_rejects_bad_input_and_too_little_audio(self):
        for hours in (0, hf_audio.MAX_HOURS + 1, float("nan")):
            with self.assertRaises(hf_audio.SampleError):
                self.plan([row(1)], hours)
        with self.assertRaises(hf_audio.SampleError):
            hf_audio.make_plan(SOURCE, "../en", 1, set(), read=lambda _url: [row(1)])
        with self.assertRaisesRegex(hf_audio.SampleError, "only"):
            self.plan([], 1)

    def test_source_must_be_approved_and_allowed_for_evaluation(self):
        self.assertRegex(hf_audio.load_source()["revision"], r"^[0-9a-f]{40}$")
        spec = json.loads(hf_audio.SPEC.read_text())
        source = next(item for item in spec["sources"] if item["id"] == hf_audio.SOURCE)
        source["allowed_uses"] = ["training"]
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "spec.json"
            path.write_text(json.dumps(spec))
            with self.assertRaisesRegex(hf_audio.SampleError, "evaluation"):
                hf_audio.load_source(path)


class FetchTest(unittest.TestCase):
    """Downloads from a local server that can cut the first response short."""

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.dest = Path(temp.name) / "audio"
        self.body = tar_bytes(range(20))
        self.requests = []
        self.cut = None
        case = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                case.requests.append(self.path)
                if not self.path.endswith("0000.tar"):
                    self.send_error(404)
                    return
                body = case.body
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                if case.cut and len(case.requests) == 1:
                    body = body[: case.cut]
                with contextlib.suppress(OSError):
                    self.wfile.write(body)

            def log_message(self, *_args):
                pass

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        hub = mock.patch.object(hf_audio, "HUB", f"http://127.0.0.1:{server.server_port}")
        hub.start()
        self.addCleanup(hub.stop)
        self.fetch = functools.partial(hf_audio.fetch, pause=lambda _seconds: None)

    def plan(self, numbers, shard="0000"):
        names = [name(number) for number in numbers]
        return {**SOURCE, "language": "en", "shards": {shard: names}}

    def saved(self):
        return sorted(path.name for path in self.dest.iterdir())

    def test_keeps_only_planned_recordings(self):
        record = self.fetch(self.plan([2, 5]), self.dest)
        self.assertEqual(self.saved(), [f"{name(2)}.webm", f"{name(5)}.webm"])
        self.assertEqual(list(record["sha256"]), [name(2), name(5)])
        self.assertIn(f"/resolve/{'f' * 40}/data/en/audio/0000.tar", self.requests[0])

    def test_resumes_after_a_dropped_connection(self):
        with tarfile.open(fileobj=io.BytesIO(self.body)) as archive:
            start = archive.getmembers()[5].offset
        for cut in (start + 20_000, start):
            with self.subTest(inside_a_recording=cut > start):
                self.check_resume(cut)

    def check_resume(self, cut):
        self.cut = cut
        self.requests.clear()
        errors = io.StringIO()
        with contextlib.redirect_stderr(errors):
            record = self.fetch(self.plan([2, 5, 9]), self.dest)
        self.assertEqual(len(self.requests), 2)
        self.assertIn("trying again", errors.getvalue())
        self.assertEqual(self.saved(), [f"{name(number)}.webm" for number in (2, 5, 9)])
        self.assertEqual(len(record["sha256"]), 3)
        for path in self.dest.iterdir():
            number = int(path.stem, 16)
            self.assertEqual(path.read_bytes(), f"audio {number} ".encode() * 5000)
            path.unlink()

    def test_missing_files_fail_without_retrying(self):
        with self.assertRaisesRegex(hf_audio.SampleError, "404"):
            self.fetch(self.plan([1], shard="0001"), self.dest)
        self.assertEqual(len(self.requests), 1)
        with self.assertRaisesRegex(hf_audio.SampleError, "no audio for 1"):
            self.fetch(self.plan([1, 99]), self.dest)


if __name__ == "__main__":
    unittest.main()

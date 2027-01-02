import contextlib
import io
import json
import os
import subprocess
import sys
import tarfile
import tempfile
import time
import tomllib
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).parent))
import l4_bench  # noqa: E402

URLS = {
    "image": "https://bucket.test/image?X-Amz-Signature=a&b=c",
    "inputs": "https://bucket.test/inputs",
    "results": "https://bucket.test/results",
    "weights": "https://models.test/model.gguf",
}


def boot_script(diarization_image=None, from_hf=False):
    return l4_bench.build_user_data(
        URLS, 60, ["--repeat", "2"], "AWS g6.xlarge", diarization_image, "sap-gpu:bench", from_hf
    )


class BootScriptTest(unittest.TestCase):
    """Runs the real boot script with fake system commands."""

    def boot(self, docker_exit=0, diarization_image=None, hf_script=None):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        fake = root / "bin"
        fake.mkdir()
        inputs = root / "inputs-src"
        (inputs / "audio").mkdir(parents=True)
        (inputs / "model.toml").write_text("schema = 1\n")
        if hf_script:
            (inputs / "audio").rmdir()
            (inputs / "hf_audio.py").write_text(hf_script)
        else:
            (inputs / "audio" / "two words.wav").write_text("audio")
        with tarfile.open(root / "inputs.tar.gz", "w:gz") as archive:
            archive.add(inputs, ".")
        calls = root / "calls"
        scripts = {
            "shutdown": "",
            "nvidia-smi": 'case "$*" in *-l*) echo "t, 90, 5000, 70";; esac',
            "docker": (
                'case "$1" in load) cat >/dev/null;; '
                f'run) case "$*" in *gpu-bench*) exit {docker_exit};; esac;; esac'
            ),
            "curl": f"""out=; prev=
for arg in "$@"; do
  [ "$prev" = -o ] && out="$arg"
  [ "$prev" = -T ] && cp "$arg" "{root}/uploaded.tar.gz"
  prev="$arg"
done
case "$*" in
  *bucket.test/inputs*) cp "{root}/inputs.tar.gz" "$out";;
  *model.gguf*) echo weights >"$out";;
  *bucket.test/image*) echo image | gzip;;
esac""",
        }
        for name, body in scripts.items():
            path = fake / name
            path.write_text(f'#!/bin/bash\necho "{name} $*" >>"{calls}"\n{body}\n')
            path.chmod(0o755)
        subprocess.run(
            ["bash", "-c", boot_script(diarization_image, hf_script is not None)],
            env={
                "PATH": f"{fake}:{os.environ['PATH']}",
                "SAP_BENCH_WORK": str(root / "work"),
            },
            check=False,
            timeout=60,
        )
        with tarfile.open(root / "uploaded.tar.gz") as archive:
            code = archive.extractfile("./exit-code").read().decode().strip()
            log = archive.extractfile("./bench.log").read().decode()
        return calls.read_text().splitlines(), code, log

    def test_schedules_shutdown_first_and_shuts_down_last(self):
        calls, code, _ = self.boot()
        self.assertEqual(calls[0], "shutdown -h +60")
        self.assertEqual(calls[-1], "shutdown -h now")
        self.assertEqual(code, "0")
        bench = next(call for call in calls if "gpu-bench" in call)
        self.assertIn("--audio /inputs/audio/two words.wav", bench)
        self.assertIn("--repeat 2", bench)
        self.assertNotIn("--diarization-url", bench)

    def test_failure_still_uploads_the_log_and_shuts_down(self):
        calls, code, log = self.boot(docker_exit=7)
        self.assertEqual(code, "7")
        self.assertIn("exit code 7", log)
        self.assertEqual(calls[-1], "shutdown -h now")

    def test_hugging_face_audio_is_downloaded_before_the_benchmark(self):
        calls, code, _ = self.boot(
            hf_script="import pathlib, sys\n"
            "dest = pathlib.Path(sys.argv[sys.argv.index('--dest') + 1])\n"
            "dest.mkdir()\n(dest / 'abc.webm').write_text('audio')\n"
        )
        self.assertEqual(code, "0")
        bench = next(call for call in calls if "gpu-bench" in call)
        self.assertIn("--audio /inputs/audio/abc.webm", bench)

    def test_failed_hugging_face_download_stops_before_the_benchmark(self):
        calls, code, _ = self.boot(hf_script="raise SystemExit(1)")
        self.assertEqual(code, "1")
        self.assertFalse(any("gpu-bench" in call for call in calls))
        self.assertEqual(calls[-1], "shutdown -h now")

    def test_signed_urls_are_not_logged(self):
        _, _, log = self.boot()
        self.assertNotIn("X-Amz-Signature", log)

    def test_diarization_service_is_started_and_used(self):
        calls, code, _ = self.boot(diarization_image="sap-diarization:bench")
        self.assertEqual(code, "0")
        bench = next(call for call in calls if "gpu-bench" in call)
        self.assertIn("--diarization-url http://127.0.0.1:8080", bench)


class FakeAws:
    """Records calls and uploads results once the instance has started."""

    def __init__(self, exit_code="0", with_results=True):
        self.ec2, self.s3, self.ssm = mock.Mock(), mock.Mock(), mock.Mock()
        self.objects = {}
        self.exit_code, self.with_results = exit_code, with_results
        self.ssm.get_parameter.return_value = {"Parameter": {"Value": "ami-1"}}
        self.ec2.describe_images.return_value = {
            "Images": [
                {
                    "ImageId": "ami-1",
                    "RootDeviceName": "/dev/sda1",
                    "BlockDeviceMappings": [
                        {"DeviceName": "/dev/sda1", "Ebs": {"VolumeSize": 75}},
                        {"DeviceName": "/dev/sdb", "VirtualName": "ephemeral0"},
                    ],
                }
            ]
        }
        self.ec2.run_instances.side_effect = self.start
        self.ec2.describe_instances.return_value = {
            "Reservations": [{"Instances": [{"State": {"Name": "terminated"}}]}]
        }
        self.s3.generate_presigned_url.side_effect = (
            lambda action, Params, ExpiresIn: f"https://s3.test/{Params['Key']}"
        )
        self.s3.upload_file.side_effect = lambda path, bucket, key: self.objects.update(
            {key: Path(path).read_bytes()}
        )
        self.s3.list_objects_v2.side_effect = lambda Bucket, Prefix, MaxKeys: {
            "Contents": [{"Key": key} for key in self.objects if key.startswith(Prefix)]
        }
        self.s3.download_file.side_effect = lambda bucket, key, path: Path(path).write_bytes(
            self.objects[key]
        )

    def start(self, **_request):
        if self.with_results:
            inputs = next(key for key in self.objects if key.endswith("inputs.tar.gz"))
            files = {
                "exit-code": self.exit_code,
                "bench.log": "log line",
                "gpu.csv": "t, 0, 10, 20\nt, 80, 5000, 70\nt, 100, 6000, 70\n",
                "results.json": json.dumps(
                    {
                        "audio_seconds": 600,
                        "stages": [
                            {"stage": "asr", "median_rtfx": 50.0, "usd_per_audio_hour": 0.0161}
                        ],
                    }
                ),
            }
            buffer = io.BytesIO()
            with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
                for name, text in files.items():
                    info = tarfile.TarInfo(name)
                    info.size = len(text)
                    archive.addfile(info, io.BytesIO(text.encode()))
            self.objects[inputs.replace("inputs", "results")] = buffer.getvalue()
        return {"Instances": [{"InstanceId": "i-1"}]}

    def clients(self):
        return {"ec2": self.ec2, "s3": self.s3, "ssm": self.ssm}


class RunTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        (self.root / "a.wav").write_bytes(b"audio")
        for target, value in {
            "image_id": mock.Mock(return_value="a" * 64),
            "save_images": mock.Mock(side_effect=lambda _, path: path.write_bytes(b"image")),
        }.items():
            patcher = mock.patch.object(l4_bench, target, value)
            patcher.start()
            self.addCleanup(patcher.stop)

    def run_bench(self, aws, *extra):
        argv = ["run", "--bucket", "b", "--audio", str(self.root / "a.wav")]
        argv += ["--output", str(self.root / "out"), *extra]
        text = io.StringIO()
        errors = io.StringIO()
        with (
            mock.patch.object(l4_bench, "clients", return_value=aws.clients()),
            contextlib.redirect_stdout(text),
            contextlib.redirect_stderr(errors),
        ):
            return l4_bench.main(argv), text.getvalue(), errors.getvalue()

    def test_successful_run_reports_results_and_deletes_the_instance(self):
        aws = FakeAws()
        code, text, errors = self.run_bench(aws, "--yes")
        self.assertEqual(code, 0, errors)
        self.assertIn("$0.80", text)
        self.assertIn("asr: 50.0x real time, $0.0161 per audio hour", text)
        self.assertIn("6000 MiB peak, 90.0% mean use", text)
        aws.ec2.terminate_instances.assert_called_once_with(InstanceIds=["i-1"])
        request = aws.ec2.run_instances.call_args.kwargs
        self.assertEqual(request["InstanceInitiatedShutdownBehavior"], "terminate")
        self.assertTrue(request["BlockDeviceMappings"][0]["Ebs"]["DeleteOnTermination"])
        self.assertNotIn("KeyName", request)
        self.assertNotIn("IamInstanceProfile", request)
        self.assertNotIn("InstanceMarketOptions", request)

    def test_image_is_uploaded_once(self):
        aws = FakeAws()
        self.run_bench(aws, "--yes")
        aws.ec2.run_instances.side_effect = RuntimeError("VcpuLimitExceeded")
        code, _, errors = self.run_bench(aws, "--yes", "--spot")
        self.assertEqual(code, 1)
        self.assertIn("Service Quotas", errors)
        self.assertEqual(l4_bench.save_images.call_count, 1)
        request = aws.ec2.run_instances.call_args.kwargs
        self.assertEqual(request["InstanceMarketOptions"]["MarketType"], "spot")

    def test_hugging_face_audio_never_goes_through_s3(self):
        aws = FakeAws()
        packed = []

        def upload(path, _bucket, key):
            aws.objects[key] = True
            if key.endswith("inputs.tar.gz"):
                with tarfile.open(path) as archive:
                    packed.extend(archive.getnames())

        aws.s3.upload_file.side_effect = upload
        plan = {"language": "fr", "seconds": 3600, "estimated_bytes": 50e6, "shards": {"0000": ["a"]}}
        argv = ["run", "--bucket", "b", "--hf-language", "fr", "--yes"]
        argv += ["--output", str(self.root / "out")]
        with (
            mock.patch.object(l4_bench, "clients", return_value=aws.clients()),
            mock.patch.object(l4_bench.hf_audio, "make_plan", return_value=plan) as make_plan,
            contextlib.redirect_stdout(io.StringIO()),
        ):
            self.assertEqual(l4_bench.main(argv), 0)
        self.assertEqual(make_plan.call_args.args[1:3], ("fr", 1))
        self.assertEqual(sorted(packed), ["hf-sample.json", "hf_audio.py", "model.toml"])
        script = aws.ec2.run_instances.call_args.kwargs["UserData"]
        self.assertIn("hf_audio.py", script)

    def test_nothing_starts_without_confirmation(self):
        aws = FakeAws()
        with mock.patch.object(l4_bench.sys, "stdin", io.StringIO("")):
            code, _, errors = self.run_bench(aws)
        self.assertEqual(code, 1)
        self.assertIn("--yes", errors)
        aws.s3.upload_file.assert_not_called()
        aws.ec2.run_instances.assert_not_called()

    def test_instance_is_deleted_when_waiting_fails(self):
        aws = FakeAws(with_results=False)
        code, _, errors = self.run_bench(aws, "--yes")
        self.assertEqual(code, 1)
        self.assertIn("without uploading results", errors)
        aws.ec2.terminate_instances.assert_called_once()

        aws = FakeAws()
        with (
            mock.patch.object(l4_bench, "wait_for_results", side_effect=KeyboardInterrupt),
            self.assertRaises(KeyboardInterrupt),
        ):
            self.run_bench(aws, "--yes")
        aws.ec2.terminate_instances.assert_called_once()

    def test_failed_benchmark_prints_the_log(self):
        code, text, _ = self.run_bench(FakeAws(exit_code="7"), "--yes")
        self.assertEqual(code, 1)
        self.assertIn("log line", text)


class HelpersTest(unittest.TestCase):
    def test_waiting_stops_at_the_deadline(self):
        aws = FakeAws()
        aws.ec2.describe_instances.return_value = {
            "Reservations": [{"Instances": [{"State": {"Name": "running"}}]}]
        }
        deadline = time.monotonic() + 0.05
        self.assertFalse(
            l4_bench.wait_for_results(aws.ec2, aws.s3, "b", "k", "i-1", deadline, 0.01)
        )

    def test_weights_match_the_manifest_and_fetch_script(self):
        weights = tomllib.loads(l4_bench.MANIFEST.read_text())["weights"]
        fetch = Path(__file__).with_name("fetch-models.sh").read_text()
        self.assertIn(l4_bench.WEIGHTS_URL, fetch)
        self.assertIn(weights["sha256"], fetch)
        self.assertEqual(weights["uri"].split("/")[-1], l4_bench.WEIGHTS_URL.split("/")[-1])

    def test_arguments_after_the_separator_go_to_the_benchmark(self):
        args = l4_bench.parse_args(
            ["run", "--bucket", "b", "--audio", "a", "--", "--batch-size", "16"]
        )
        self.assertEqual(args.bench_args, ["--batch-size", "16"])

    def test_cleanup_only_touches_the_benchmark_prefix(self):
        aws = FakeAws()
        aws.ec2.describe_instances.return_value = {"Reservations": []}
        aws.s3.get_paginator.return_value.paginate.return_value = [
            {"Contents": [{"Key": "sap-l4-bench/images/x"}]}
        ]
        aws.s3.delete_objects.return_value = {}
        args = l4_bench.parse_args(["cleanup", "--bucket", "b", "--yes"])
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(l4_bench.command_cleanup(args, aws.clients()), 0)
        aws.s3.get_paginator.return_value.paginate.assert_called_with(
            Bucket="b", Prefix="sap-l4-bench/"
        )
        aws.ec2.terminate_instances.assert_not_called()


if __name__ == "__main__":
    unittest.main()

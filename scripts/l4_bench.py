#!/usr/bin/env python3
"""Run `sap gpu-bench` on one short-lived AWS GPU instance and bring back the results.

The instance has no AWS credentials, no SSH key and no open ports. It reads its inputs and
writes its results through signed S3 URLs that expire. It deletes itself when the benchmark
ends, when it fails, and after --max-minutes whatever happens.

Needs boto3 and AWS credentials on this machine. See docs/gpu-benchmark.md.
"""

import argparse
import csv
import gzip
import io
import json
import shlex
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import uuid
from datetime import datetime, timezone
from pathlib import Path

import hf_audio

ROOT = Path(__file__).resolve().parent.parent
MANIFEST = ROOT / "config/models/qwen3-asr-1.7b-q8_0.toml"
WEIGHTS_URL = (
    "https://huggingface.co/handy-computer/Qwen3-ASR-1.7B-gguf/resolve/"
    "3555bd238a8572bbace3ebf60d23b036dc0a5dbe/Qwen3-ASR-1.7B-Q8_0.gguf"
)
DIARIZATION_MODELS = ("pyannote-segmentation", "3dspeaker-embedding")
AMI_PARAMETER = (
    "/aws/service/deeplearning/ami/x86_64/"
    "base-oss-nvidia-driver-gpu-ubuntu-22.04/latest/ami-id"
)
PREFIX = "sap-l4-bench"
TAG = "sap-l4-bench"
# Linux on-demand prices in us-east-1, December 2026. Pass --price-per-hour elsewhere.
PRICES = {"g6.xlarge": 0.8048, "g6.2xlarge": 0.9776}
LIVE_STATES = ["pending", "running", "stopping", "stopped", "shutting-down"]


class BenchError(Exception):
    """A problem with a message meant for the person running the script."""


def build_user_data(
    urls, max_minutes, bench_args, hardware, diarization_image, image, from_hf=False
):
    """Returns the boot script. Scheduling the shutdown must stay its first action."""
    quoted = {name: shlex.quote(url) for name, url in urls.items()}
    diarization = ""
    if diarization_image:
        diarization = f"""
docker run -d --name diarization --network host \\
  -v "$WORK/inputs/diarization/pyannote-segmentation:/models/pyannote-segmentation:ro" \\
  -v "$WORK/inputs/diarization/3dspeaker-embedding:/models/3dspeaker-embedding:ro" \\
  {shlex.quote(diarization_image)}
for _ in $(seq 60); do
  curl -fsS http://127.0.0.1:8080/health >/dev/null 2>&1 && break
  sleep 2
done
curl -fsS http://127.0.0.1:8080/health >/dev/null
BENCH+=(--diarization-url http://127.0.0.1:8080)
"""
    start_audio = wait_audio = ""
    if from_hf:
        # Written to the instance's own disk only, so it is deleted with the instance.
        start_audio = """
python3 "$WORK/inputs/hf_audio.py" fetch --plan "$WORK/inputs/hf-sample.json" \\
  --dest "$WORK/inputs/audio" --record "$WORK/out/hf-sample.json" &
AUDIO=$!"""
        wait_audio = '\nwait "$AUDIO"'
    extra = " ".join(shlex.quote(arg) for arg in bench_args)
    return f"""#!/bin/bash
# Delete this instance after {max_minutes} minutes even if everything below fails.
shutdown -h +{max_minutes}
set -uo pipefail

if [ -d /opt/dlami/nvme ]; then DISK=/opt/dlami/nvme; else DISK=/var/tmp; fi
WORK="${{SAP_BENCH_WORK:-$DISK/sap-bench}}"
mkdir -p "$WORK/out"
chmod 777 "$WORK/out"
exec >"$WORK/out/bench.log" 2>&1

finish() {{
  code=$?
  trap - EXIT
  echo "exit code $code"
  echo "$code" >"$WORK/out/exit-code"
  tar -czf "$WORK/results.tar.gz" -C "$WORK/out" .
  curl -fsS --retry 5 -T "$WORK/results.tar.gz" {quoted["results"]}
  shutdown -h now
}}
trap finish EXIT
set -e

date -u +"started %FT%TZ"
curl -fsSL --retry 5 -o "$WORK/inputs.tar.gz" {quoted["inputs"]}
mkdir -p "$WORK/inputs"
tar -xzf "$WORK/inputs.tar.gz" -C "$WORK/inputs"{start_audio}
curl -fsSL --retry 5 -o "$WORK/model.gguf" {quoted["weights"]} &
WEIGHTS=$!
curl -fsSL --retry 5 {quoted["image"]} | gunzip | docker load
wait "$WEIGHTS"{wait_audio}
chmod -R a+rX "$WORK/inputs" "$WORK/model.gguf"

for _ in $(seq 60); do nvidia-smi >/dev/null 2>&1 && break; sleep 2; done
nvidia-smi
nvidia-smi --query-gpu=timestamp,utilization.gpu,memory.used,power.draw \\
  --format=csv,noheader,nounits -l 1 >"$WORK/out/gpu.csv" &

BENCH=(gpu-bench --manifest /inputs/model.toml --weights /model.gguf
  --hardware {shlex.quote(hardware)} --output /out/results.json)
for file in "$WORK"/inputs/audio/*; do BENCH+=(--audio "/inputs/audio/$(basename "$file")"); done
{diarization}
date -u +"benchmark started %FT%TZ"
docker run --rm --gpus all --network host \\
  -v "$WORK/inputs:/inputs:ro" -v "$WORK/model.gguf:/model.gguf:ro" -v "$WORK/out:/out" \\
  {shlex.quote(image)} "${{BENCH[@]}}" {extra}
date -u +"finished %FT%TZ"
"""


def build_inputs(destination, manifest, audio, diarization_models, sample=None):
    """Packs the manifest, recordings or Hugging Face plan, and optional diarization models."""
    names = [path.name for path in audio]
    if len(set(names)) != len(names):
        raise BenchError("two recordings have the same file name; rename one")
    with tarfile.open(destination, "w:gz") as archive:
        archive.add(manifest, "model.toml")
        for path in audio:
            archive.add(path, f"audio/{path.name}")
        if sample:
            content = json.dumps(sample).encode()
            entry = tarfile.TarInfo("hf-sample.json")
            entry.size = len(content)
            archive.addfile(entry, io.BytesIO(content))
            archive.add(hf_audio.__file__, "hf_audio.py")
        if diarization_models:
            for name in DIARIZATION_MODELS:
                source = diarization_models / name
                if not source.is_dir():
                    raise BenchError(f"{source} is missing; run scripts/fetch-models.sh")
                archive.add(source, f"diarization/{name}")


def image_id(image):
    """Returns the local Docker image id, so that an unchanged image is uploaded once."""
    result = subprocess.run(
        ["docker", "image", "inspect", "--format", "{{.Id}} {{.Architecture}}", image],
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        raise BenchError(f"Docker image {image} was not found; build it first")
    digest, architecture = result.stdout.split()
    if architecture != "amd64":
        raise BenchError(f"{image} is built for {architecture}; GPU instances need amd64")
    return digest.removeprefix("sha256:")


def save_images(images, destination):
    """Writes the images to one compressed archive."""
    with subprocess.Popen(["docker", "save", *images], stdout=subprocess.PIPE) as process:
        with gzip.open(destination, "wb", compresslevel=1) as output:
            shutil.copyfileobj(process.stdout, output, 1024 * 1024)
    if process.returncode != 0:
        raise BenchError("docker save failed")


def object_exists(s3, bucket, key):
    """Returns whether an object exists."""
    listed = s3.list_objects_v2(Bucket=bucket, Prefix=key, MaxKeys=1)
    return any(item["Key"] == key for item in listed.get("Contents", []))


def launch_request(image, args, user_data, run_id):
    """Builds the RunInstances request for a described AMI."""
    root = next(
        disk
        for disk in image["BlockDeviceMappings"]
        if disk["DeviceName"] == image["RootDeviceName"]
    )
    tags = [{"Key": "Name", "Value": f"{TAG}-{run_id}"}, {"Key": TAG, "Value": run_id}]
    request = {
        "ImageId": image["ImageId"],
        "InstanceType": args.instance_type,
        "MinCount": 1,
        "MaxCount": 1,
        # Turns the instance's own `shutdown` into deletion instead of a billed stopped disk.
        "InstanceInitiatedShutdownBehavior": "terminate",
        "BlockDeviceMappings": [
            {
                "DeviceName": root["DeviceName"],
                "Ebs": {
                    "DeleteOnTermination": True,
                    "VolumeSize": root["Ebs"]["VolumeSize"],
                    "VolumeType": "gp3",
                },
            }
        ],
        "MetadataOptions": {"HttpTokens": "required"},
        "TagSpecifications": [
            {"ResourceType": kind, "Tags": tags} for kind in ("instance", "volume")
        ],
        "UserData": user_data,
    }
    if args.subnet_id:
        request["SubnetId"] = args.subnet_id
    if args.spot:
        request["InstanceMarketOptions"] = {
            "MarketType": "spot",
            "SpotOptions": {
                "SpotInstanceType": "one-time",
                "InstanceInterruptionBehavior": "terminate",
            },
        }
    return request


def explain_launch_error(error):
    """Turns common launch failures into something actionable."""
    text = str(error)
    if "VcpuLimitExceeded" in text or "MaxSpotInstanceCountExceeded" in text:
        return (
            "AWS refused the launch because of the GPU quota. In Service Quotas, EC2, ask for "
            "at least 4 vCPUs of 'Running On-Demand G and VT instances', or of 'All G and VT "
            "Spot Instance Requests' for --spot. They are separate."
        )
    if "InsufficientInstanceCapacity" in text:
        return "AWS has no capacity for this instance type right now; try later or another region."
    return f"could not launch the instance: {text}"


def wait_for_results(ec2, s3, bucket, key, instance_id, deadline, poll_seconds=15):
    """Waits for the results object. Returns False if the instance ended without one."""
    while time.monotonic() < deadline:
        if object_exists(s3, bucket, key):
            return True
        if instance_state(ec2, instance_id) in ("terminated", "shutting-down", "stopped"):
            # The upload may have finished between the two checks.
            return object_exists(s3, bucket, key)
        time.sleep(poll_seconds)
    return object_exists(s3, bucket, key)


def instance_state(ec2, instance_id):
    """Returns the instance state name."""
    try:
        found = ec2.describe_instances(InstanceIds=[instance_id])["Reservations"]
    except Exception as error:  # A new instance can be unknown for a few seconds.
        if "InvalidInstanceID.NotFound" in str(error):
            return "pending"
        raise
    return found[0]["Instances"][0]["State"]["Name"] if found else "terminated"


def gpu_summary(text):
    """Summarises the nvidia-smi samples."""
    rows = []
    for row in csv.reader(io.StringIO(text)):
        try:
            rows.append((float(row[1]), float(row[2])))
        except (IndexError, ValueError):
            continue
    if not rows:
        return None
    busy = [use for use, _ in rows if use > 0]
    return {
        "peak_memory_mib": max(memory for _, memory in rows),
        "mean_utilization_while_busy": round(sum(busy) / len(busy), 1) if busy else 0.0,
    }


def show_results(directory):
    """Prints the results and returns whether the benchmark succeeded."""
    code = directory / "exit-code"
    results = directory / "results.json"
    if not code.is_file() or code.read_text().strip() != "0" or not results.is_file():
        log = directory / "bench.log"
        tail = log.read_text(errors="replace").splitlines()[-25:] if log.is_file() else []
        print("The benchmark failed. Last log lines:\n  " + "\n  ".join(tail))
        return False
    report = json.loads(results.read_text())
    print(f"Audio per run: {report['audio_seconds'] / 60:.1f} min")
    for stage in report["stages"]:
        cost = stage["usd_per_audio_hour"]
        price = f", ${cost:.4f} per audio hour" if cost is not None else ""
        print(f"  {stage['stage']}: {stage['median_rtfx']:.1f}x real time{price}")
    samples = directory / "gpu.csv"
    gpu = gpu_summary(samples.read_text()) if samples.is_file() else None
    if gpu:
        print(
            f"  GPU: {gpu['peak_memory_mib']:.0f} MiB peak, "
            f"{gpu['mean_utilization_while_busy']}% mean use while busy"
        )
    return True


def confirm(question, assume_yes):
    """Asks before anything that costs money or deletes data."""
    if assume_yes:
        return
    if not sys.stdin.isatty():
        raise BenchError("pass --yes to run without a prompt")
    if input(f"{question} Type yes to continue: ").strip().lower() != "yes":
        raise BenchError("cancelled; nothing was changed")


def clients(region):
    """Creates AWS clients."""
    try:
        import boto3
        from botocore.config import Config
    except ImportError:
        raise BenchError("boto3 is required: python3 -m pip install boto3") from None
    session = boto3.Session(region_name=region)
    return {
        "ec2": session.client("ec2"),
        "ssm": session.client("ssm"),
        "s3": session.client("s3", config=Config(signature_version="s3v4")),
    }


def command_run(args, aws):
    """Uploads inputs, runs the benchmark and downloads the results."""
    price = args.price_per_hour
    if price is None:
        price = PRICES.get(args.instance_type)
    if price is None:
        raise BenchError(f"pass --price-per-hour for {args.instance_type}")
    audio = args.audio or []
    for path in audio:
        if not path.is_file():
            raise BenchError(f"{path} is not a file")
    sample = None
    if args.hf_language:
        try:
            sample = hf_audio.make_plan(
                hf_audio.load_source(),
                args.hf_language,
                args.hf_hours,
                hf_audio.load_blocklist(),
            )
        except hf_audio.SampleError as error:
            raise BenchError(str(error)) from error
        print(f"From Hugging Face: {hf_audio.describe(sample)}.")
    images = [args.image] + ([args.diarization_image] if args.diarization_image else [])
    image_key = f"{PREFIX}/images/{'-'.join(image_id(name)[:16] for name in images)}.tar.gz"
    run_id = f"{datetime.now(timezone.utc):%Y%m%d-%H%M%S}-{uuid.uuid4().hex[:6]}"
    inputs_key = f"{PREFIX}/runs/{run_id}/inputs.tar.gz"
    results_key = f"{PREFIX}/runs/{run_id}/results.tar.gz"
    output = args.output / run_id
    bench_args = ["--price-per-hour", str(price), *args.bench_args]

    print(
        f"Run {run_id}: one {args.instance_type} {'Spot' if args.spot else 'on-demand'} "
        f"instance in {args.region}, deleted after {args.max_minutes} minutes at the latest.\n"
        f"Most this run can cost: ${price * args.max_minutes / 60:.2f} at the on-demand price, "
        "plus a few cents for disk and storage."
    )
    confirm("This starts a paid instance.", args.yes)

    ec2, s3, ssm = aws["ec2"], aws["s3"], aws["ssm"]
    with tempfile.TemporaryDirectory() as directory:
        inputs = Path(directory) / "inputs.tar.gz"
        models = args.diarization_models if args.diarization_image else None
        build_inputs(inputs, args.manifest, audio, models, sample)
        if object_exists(s3, args.bucket, image_key):
            print("The image is already uploaded.")
        else:
            print("Saving and uploading the image. This happens once per build.")
            archive = Path(directory) / "image.tar.gz"
            save_images(images, archive)
            s3.upload_file(str(archive), args.bucket, image_key)
        s3.upload_file(str(inputs), args.bucket, inputs_key)

    expires = (args.max_minutes + 30) * 60

    def sign(action, key):
        return s3.generate_presigned_url(
            action, Params={"Bucket": args.bucket, "Key": key}, ExpiresIn=expires
        )

    user_data = build_user_data(
        {
            "image": sign("get_object", image_key),
            "inputs": sign("get_object", inputs_key),
            "results": sign("put_object", results_key),
            "weights": args.weights_url,
        },
        args.max_minutes,
        bench_args,
        f"AWS {args.instance_type} {args.region}",
        args.diarization_image,
        args.image,
        from_hf=sample is not None,
    )
    if len(user_data.encode()) > 16384:
        raise BenchError("the boot script is over the 16 KiB EC2 limit")
    ami = args.ami or ssm.get_parameter(Name=AMI_PARAMETER)["Parameter"]["Value"]
    image = ec2.describe_images(ImageIds=[ami])["Images"][0]
    try:
        launched = ec2.run_instances(**launch_request(image, args, user_data, run_id))
    except Exception as error:
        raise BenchError(explain_launch_error(error)) from error
    instance_id = launched["Instances"][0]["InstanceId"]
    print(f"Started {instance_id}. Waiting for results.")
    try:
        deadline = time.monotonic() + (args.max_minutes + 5) * 60
        found = wait_for_results(ec2, s3, args.bucket, results_key, instance_id, deadline)
    finally:
        # Also covers Ctrl-C and lost connections to S3.
        ec2.terminate_instances(InstanceIds=[instance_id])
        print(f"Asked AWS to delete {instance_id}.")
    if not found:
        raise BenchError("the instance ended without uploading results")
    output.mkdir(parents=True)
    archive = output / "results.tar.gz"
    s3.download_file(args.bucket, results_key, str(archive))
    with tarfile.open(archive) as contents:
        contents.extractall(output, filter="data")
    print(f"Saved to {output}")
    return 0 if show_results(output) else 1


def find_instances(ec2):
    """Lists benchmark instances that still exist."""
    found = ec2.describe_instances(
        Filters=[
            {"Name": "tag-key", "Values": [TAG]},
            {"Name": "instance-state-name", "Values": LIVE_STATES},
        ]
    )
    return [item for group in found["Reservations"] for item in group["Instances"]]


def command_status(args, aws):
    """Lists benchmark instances and stored data."""
    instances = find_instances(aws["ec2"])
    for item in instances:
        print(f"{item['InstanceId']} {item['InstanceType']} {item['State']['Name']}")
    if not instances:
        print(f"No benchmark instances in {args.region}.")
    return 0


def command_cleanup(args, aws):
    """Deletes benchmark instances and everything under the benchmark prefix."""
    instances = [item["InstanceId"] for item in find_instances(aws["ec2"])]
    s3 = aws["s3"]
    keys = []
    for page in s3.get_paginator("list_objects_v2").paginate(
        Bucket=args.bucket, Prefix=f"{PREFIX}/"
    ):
        keys += [item["Key"] for item in page.get("Contents", [])]
    if not instances and not keys:
        print("Nothing to delete.")
        return 0
    confirm(
        f"This deletes {len(instances)} instance(s) and {len(keys)} object(s) under "
        f"s3://{args.bucket}/{PREFIX}/, and can't be undone.",
        args.yes,
    )
    if instances:
        aws["ec2"].terminate_instances(InstanceIds=instances)
    for start in range(0, len(keys), 1000):
        batch = [{"Key": key} for key in keys[start : start + 1000]]
        failed = s3.delete_objects(Bucket=args.bucket, Delete={"Objects": batch}).get("Errors")
        if failed:
            raise BenchError(f"could not delete {failed[0]['Key']}: {failed[0]['Message']}")
    print("Deleted.")
    return 0


def parse_args(argv):
    """Parses arguments. Anything after `--` goes to `sap gpu-bench`."""
    bench_args = []
    if "--" in argv:
        split = argv.index("--")
        argv, bench_args = argv[:split], argv[split + 1 :]
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", maxsplit=1)[0])
    parser.add_argument("--region", default="us-east-1")
    commands = parser.add_subparsers(dest="command", required=True)
    run = commands.add_parser("run", help="run the benchmark; asks before spending money")
    run.add_argument("--bucket", required=True, help="S3 bucket in the same region")
    source = run.add_mutually_exclusive_group(required=True)
    source.add_argument("--audio", nargs="+", type=Path, help="public recordings to upload")
    source.add_argument(
        "--hf-language",
        help="let the instance download YODAS v3 audio in this language, such as en",
    )
    run.add_argument(
        "--hf-hours", type=float, default=1, help="hours of audio with --hf-language (default 1)"
    )
    run.add_argument("--image", default="sap-gpu:bench", help="local Docker image")
    run.add_argument("--diarization-image", help="also time this local onnx-diarization image")
    run.add_argument("--diarization-models", type=Path, default=ROOT / "docker/models")
    run.add_argument("--manifest", type=Path, default=MANIFEST)
    run.add_argument("--weights-url", default=WEIGHTS_URL)
    run.add_argument("--instance-type", default="g6.xlarge")
    run.add_argument("--price-per-hour", type=float)
    run.add_argument("--max-minutes", type=int, default=60)
    run.add_argument("--spot", action="store_true")
    run.add_argument("--subnet-id", help="needed only without a default VPC")
    run.add_argument("--ami", help="default: latest Ubuntu 22.04 Deep Learning Base GPU AMI")
    run.add_argument("--output", type=Path, default=Path("l4-bench-results"))
    run.add_argument("--yes", action="store_true", help="skip the prompt")
    run.set_defaults(handler=command_run)
    status = commands.add_parser("status", help="list instances that still exist")
    status.set_defaults(handler=command_status)
    cleanup = commands.add_parser("cleanup", help="delete instances and uploaded data")
    cleanup.add_argument("--bucket", required=True)
    cleanup.add_argument("--yes", action="store_true", help="skip the prompt")
    cleanup.set_defaults(handler=command_cleanup)
    args = parser.parse_args(argv)
    args.bench_args = bench_args
    if args.command == "run" and not 10 <= args.max_minutes <= 240:
        parser.error("--max-minutes must be between 10 and 240")
    return args


def main(argv=None):
    """Runs the command line."""
    args = parse_args(sys.argv[1:] if argv is None else argv)
    try:
        return args.handler(args, clients(args.region))
    except BenchError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())

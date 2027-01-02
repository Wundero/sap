# GPU speed and cost benchmark

`sap gpu-bench` measures how fast one machine processes recordings. It uses the same GPU
child process, segment batching and diarization client as the worker, but reads local files
and needs no Postgres or object store.

**RTFx** is audio length divided by processing time, so higher is faster. Cost per audio hour
is the machine's hourly price divided by RTFx. That assumes a fully busy machine, so divide it
by the share of time the GPU is really busy (for example 0.3) to estimate a bill.

Use public recordings only, never real sessions. The command takes plain files and doesn't
read corpus manifests. If you take files from an evaluation corpus, choose ones whose
`allowed_uses` include `evaluation`.

## 1. Run it on a local GPU first

This finds bugs for free. An L4 has about 30% of an RTX 4090's memory bandwidth and 73% of its
FP16 compute, so expect roughly 30-73% of its speed.

```bash
scripts/fetch-models.sh
docker build -f services/sap/Dockerfile.gpu -t sap-gpu:bench .

docker run --rm --gpus all \
  -v "$PWD/config/models:/manifests:ro" \
  -v "$PWD/docker/models/qwen3-asr-gguf:/weights:ro" \
  -v "$PWD/bench-audio:/audio:ro" \
  sap-gpu:bench gpu-bench \
  --manifest /manifests/qwen3-asr-1.7b-q8_0.toml \
  --weights /weights/Qwen3-ASR-1.7B-Q8_0.gguf \
  --audio /audio/one.wav --audio /audio/two.wav \
  --hardware "RTX 4090"
```

- Use at least an hour of audio in total, in several files. Short runs don't fill batches.
- Try `--batch-size` 4, 8, 16 and 32 with `--parallel-segments` at least as large. The
  report's `largest_batch` shows whether batches really filled, and
  `out_of_memory_retries` shows when one was too big.
- To time diarization and the whole pipeline, start the diarization service and add
  `--network host --diarization-url http://127.0.0.1:8082`. It runs on the CPU until #203,
  and a `g6.xlarge` has only 4 vCPUs, so it may be the slowest stage.

A run fails if a recording returns no text or no speakers, or if the weights don't match the
manifest checksum.

## 2. Run it on one AWS L4

Before the first run:

- **Quota.** In Service Quotas for EC2, ask for at least 4 vCPUs of *Running On-Demand G and VT
  instances*. Spot has its own quota, *All G and VT Spot Instance Requests*.
- **Bucket.** Create a private S3 bucket in the same region.
- **Budget alert.** Set a small one in AWS Budgets. Alerts can arrive hours late, so they are a
  backup and not a limit.
- `python3 -m pip install boto3`, with credentials that may use that bucket, launch, tag,
  describe and terminate EC2 instances, and read public SSM parameters.

```bash
scripts/l4_bench.py run --bucket my-bench-bucket --audio bench-audio/*.wav \
  -- --batch-size 16 --parallel-segments 16
```

Add `--diarization-image <image>` to include the diarization service, built from
`services/onnx-diarization/Dockerfile`. Arguments after `--` go to `sap gpu-bench`.

### Let the instance download audio from Hugging Face

Use `--hf-language` in place of `--audio` to test on YODAS v3 without keeping a copy:

```bash
python3 -m pip install boto3 pyarrow
scripts/l4_bench.py run --bucket my-bench-bucket --hf-language en --hf-hours 1 \
  -- --batch-size 16 --parallel-segments 16
```

1. Your machine downloads about 10 MB of caption metadata and picks the recordings before
   anything is launched. It takes 1-60 minute recordings in dataset order and skips those whose
   captions are mostly music or silence, because `gpu-bench` fails on a recording with no text.
2. The instance streams the 8 GB audio shard from Hugging Face, keeps only those recordings
   (about 50 MB per hour) and stops after the last one.
3. The audio is deleted with the instance. It never goes to S3 or your machine.

No Hugging Face account is needed, and AWS doesn't charge for incoming traffic. You do pay for
the instance while it downloads. The dataset revision is pinned, so the same language and hours
give the same recordings on every instance type. `hf-sample.json` in the results lists them with
checksums.

- **Keep samples small.** One to three hours fill the batches. More audio costs GPU time without
  making the speed result much more accurate. Every recording is also held in memory, at about
  115 MB per hour, so the script stops at 40 hours.
- **Allow enough time.** `gpu-bench` runs everything three times by default. At 10x real time,
  two hours of audio take 36 minutes plus setup. Raise `--max-minutes` or pass `--repeat 1`.
- **Use it for speed only.** YODAS captions are mostly automatic, so they can't score accuracy.
  Use the evaluation corpus for that.
- **The recordings aren't screened** for real therapy or medical sessions. Results contain word
  and speaker counts but no transcripts. To drop a recording, add its ID to `item_ids` in
  `eval/acquisition/training-blocklist.json`.

To use the same sample on a local GPU, then delete it:

```bash
scripts/hf_audio.py plan --language en --hours 1 --output /tmp/sample.json
scripts/hf_audio.py fetch --plan /tmp/sample.json --dest /tmp/bench-audio
rm -r /tmp/bench-audio
```

The bucket keeps the compressed Docker image and small result files between runs. Delete them
with `scripts/l4_bench.py cleanup --bucket my-bench-bucket`.

### Limits and cost

The script shows the most the run can cost and asks before it starts anything. It then uploads
the image once per build, starts one `g6.xlarge`, waits, saves the results under
`l4-bench-results/`, and deletes the instance.

### What stops it from running on

1. The first line of the boot script schedules a shutdown after `--max-minutes` (60 by
   default), and shutting down deletes the instance and its disk.
2. The instance shuts itself down as soon as the benchmark ends or fails.
3. The script deletes the instance when it has the results, on errors and on Ctrl-C.

The gap is an instance that never runs its boot script while the script on your machine has
also been killed. Check after an interrupted run:

```bash
scripts/l4_bench.py status
scripts/l4_bench.py cleanup --bucket my-bench-bucket  # also deletes the uploaded image
```

The instance has no AWS credentials, SSH key or inbound access. It gets S3 links that expire
30 minutes after the time limit.

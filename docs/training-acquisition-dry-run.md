# Bulk training acquisition dry run

Generated from spec `training-1` without network access or downloads.

Command: `python3 eval/tools/acquire_bulk.py --spec eval/acquisition/training-v1.json --dry-run` (add `--data-dir <path>` to check free space on the target host).

Licence policy auto-approves: CC-BY-3.0, CC-BY-4.0, CC-BY-SA-4.0, MIT, Apache-2.0; anything else is `needs_review`.

## Paths

- `data_dir`: `/srv/sap-eval/training-v1`
- `raw_dir`: `/srv/sap-eval/training-v1/raw`
- `audio_dir`: `/srv/sap-eval/training-v1/audio`
- `input_index_dir`: `/srv/sap-eval/training-v1/index`
- `input_index_example`: `/srv/sap-eval/training-v1/index/part-00000.jsonl`
- `output_dir`: `/srv/sap-eval/training-v1/export`
- `index_dir`: `/srv/sap-eval/training-v1/export/index`
- `index_manifest_path`: `/srv/sap-eval/training-v1/export/index-manifest.json`
- `attribution_path`: `/srv/sap-eval/training-v1/export/ATTRIBUTION.md`
- `export_report_path`: `/srv/sap-eval/training-v1/export/export-report.json`
- `blocklist_path`: `eval/acquisition/training-blocklist.json`

## Sources by language

| source | language | license | status | transcript | adapter | revision | hours | bytes | cap hours | cap bytes | planned hours | planned bytes |
|---|---|---|---|---|---|---|---:|---:|---:|---:|---:|---:|
| yodas3 | en | CC-BY-3.0 | approved | automatic | hf_shards | `0f84863482334602de47c4bfe2ff8f0b1dd25a46` | 346300 | 17523404742514 (17523.40 GB) | 250 | 12650000000 (12.65 GB) | 250 | 12650000000 |
| granary-yodas | en | CC-BY-3.0 | approved | machine_made | hf_shards | `0fe23a860e3570b111e79a05ebeefc53822161e2` | 115900 | 12960000000000 (12960.00 GB) | 113 | 12650000000 (12.65 GB) | 113 | 12650000000 |
| granary-yodas | fr | CC-BY-3.0 | approved | machine_made | hf_shards | `0fe23a860e3570b111e79a05ebeefc53822161e2` | 15100 | 1690000000000 (1690.00 GB) | 113 | 12650000000 (12.65 GB) | 113 | 12650000000 |
| granary-yodas | es | CC-BY-3.0 | approved | machine_made | hf_shards | `0fe23a860e3570b111e79a05ebeefc53822161e2` | 25200 | 2820000000000 (2820.00 GB) | 113 | 12650000000 (12.65 GB) | 113 | 12650000000 |
| granary-voxpopuli | en | CC-BY-4.0 | needs_review | machine_made | hf_manifest | `0fe23a860e3570b111e79a05ebeefc53822161e2` | 500 | 15000000000 (15.00 GB) | 200 | 6000000000 (6.00 GB) | 200 | 6000000000 |
| granary-voxpopuli | fr | CC-BY-4.0 | needs_review | machine_made | hf_manifest | `0fe23a860e3570b111e79a05ebeefc53822161e2` | 200 | 6000000000 (6.00 GB) | 100 | 3000000000 (3.00 GB) | 100 | 3000000000 |
| granary-voxpopuli | es | CC-BY-4.0 | needs_review | machine_made | hf_manifest | `0fe23a860e3570b111e79a05ebeefc53822161e2` | 120 | 3600000000 (3.60 GB) | 100 | 3000000000 (3.00 GB) | 100 | 3000000000 |
| loquacious | en | CC-BY-4.0 | needs_review | human | hf_shards | `0e84cdb9e4b826afaabca5d33ec9453b11aacef3` | 25000 | 3140000000000 (3140.00 GB) | 250 | 31400000000 (31.40 GB) | 250 | 31400000000 |
| mls | en | CC-BY-4.0 | approved | human | openslr_opus | `openslr-94` | 44500 | 651000000000 (651.00 GB) | 500 | 7300000000 (7.30 GB) | 500 | 7300000000 |
| mls | fr | CC-BY-4.0 | approved | human | openslr_opus | `openslr-94` | 1100 | 16000000000 (16.00 GB) | 300 | 4400000000 (4.40 GB) | 300 | 4400000000 |
| mls | es | CC-BY-4.0 | approved | human | openslr_opus | `openslr-94` | 960 | 14000000000 (14.00 GB) | 300 | 4400000000 (4.40 GB) | 300 | 4400000000 |
| icsi | en | CC-BY-4.0 | approved | human | http_archive | `ea358f7db63cd68c59b22d7990918f326480215f` | 72 | 8880000000 (8.88 GB) | 72 | 8880000000 (8.88 GB) | 72 | 8880000000 |
| ami-remaining | en | CC-BY-4.0 | approved | human | ami_full | `a249db53de253a3a0a864c93a51d613159dfec7c` | 90 | 7500000000 (7.50 GB) | 90 | 7500000000 (7.50 GB) | 90 | 7500000000 |
| fleurs-train | en | CC-BY-4.0 | approved | human | fleurs | `70bb2e84b976b7e960aa89f1c648e09c59f894dd` | 12 | 1800000000 (1.80 GB) | 12 | 1800000000 (1.80 GB) | 12 | 1800000000 |
| fleurs-train | fr | CC-BY-4.0 | approved | human | fleurs | `70bb2e84b976b7e960aa89f1c648e09c59f894dd` | 12 | 1800000000 (1.80 GB) | 12 | 1800000000 (1.80 GB) | 12 | 1800000000 |
| fleurs-train | es | CC-BY-4.0 | approved | human | fleurs | `70bb2e84b976b7e960aa89f1c648e09c59f894dd` | 12 | 1800000000 (1.80 GB) | 12 | 1800000000 (1.80 GB) | 12 | 1800000000 |
| simsamu | fr | MIT | approved | human | hf_files | `6b639431f658d636c30dbf342074d723bf303e0f` | 3.25 | 56800000 (56.80 MB) | 3.25 | 56800000 (56.80 MB) | 3.25 | 56800000 |
| fareez | en | CC0-1.0 | needs_review | human | figshare_archive | `figshare-5545842-v1` | 51.8 | 1034153474 (1.03 GB) | 51.8 | 1034153474 (1.03 GB) | 51.8 | 1034153474 |
| peoples-speech-sa | en | CC-BY-SA-4.0 | approved | automatic | hf_shards | `f10597c5d3d3a63f8b6827701297c3afdf178272` | 3100 | 41000000000 (41.00 GB) | 500 | 6600000000 (6.60 GB) | 500 | 6600000000 |

Disabled rows:

- `yodas3` / `fr` (39300 h, 1986916083976 (1986.92 GB)): Measured: Hugging Face tree size of data/fr, read 2027-01-01. Hours estimated at 50.6 MB/h (55.7 TB / 1.1M h). Disabled until the English run is checked.
- `yodas3` / `es` (71300 h, 3609794848972 (3609.79 GB)): Measured: Hugging Face tree size of data/es, read 2027-01-01. Hours estimated at 50.6 MB/h (55.7 TB / 1.1M h). Disabled until the English run is checked.

## Totals

- approved: 14 row(s), 2390.25 planned hours, 95136800000 (95.14 GB) planned bytes
- needs_review: 5 row(s), 701.8 planned hours, 44434153474 (44.43 GB) planned bytes
- all enabled rows: 3092.05 planned hours, 139570953474 (139.57 GB) planned bytes
- disk required with 1.1x headroom: 153528048822 (153.53 GB), max_disk_bytes 200000000000 (200.00 GB)
- free disk check: skipped (pass `--data-dir /path` on the target host to check available space)

No size-cap errors. Shards will hold at most 10000 rows each.

## Sources

- `yodas3` (YODAS v3): YODAS v3 (ESPnet), CC BY 3.0 [CC-BY-3.0, approved]
- `granary-yodas` (Granary YODAS-Granary part): Granary YODAS-Granary part (NVIDIA / ESPnet), CC BY 3.0 [CC-BY-3.0, approved]
- `granary-voxpopuli` (Granary VoxPopuli part): Granary VoxPopuli labels (NVIDIA), CC BY 4.0; VoxPopuli audio CC0 [CC-BY-4.0, needs_review]
- `loquacious` (LoquaciousSet): LoquaciousSet (SpeechBrain), CC BY 3.0 / CC BY 4.0 / CC0 components [CC-BY-4.0, needs_review]
- `mls` (Multilingual LibriSpeech): Multilingual LibriSpeech (Meta), CC BY 4.0 [CC-BY-4.0, approved]
- `icsi` (ICSI meetings): ICSI Meeting Corpus (ICSI / University of Edinburgh), CC BY 4.0 [CC-BY-4.0, approved]
- `ami-remaining` (AMI remaining meetings): AMI Meeting Corpus (Edinburgh / Idiap / TNO), CC BY 4.0 [CC-BY-4.0, approved]
- `fleurs-train` (FLEURS train split): Google FLEURS speech corpus, CC BY 4.0 [CC-BY-4.0, approved]
- `simsamu` (Simsamu simulated medical dispatch calls): Simsamu simulated medical dispatch calls (medkit/LLM4ALL), MIT [MIT, approved]
- `fareez` (Fareez et al. simulated medical interviews): Fareez et al., A dataset of simulated patient-physician medical interviews (Figshare collection 5545842 v1), CC0 1.0 / article CC BY 4.0 [CC0-1.0, needs_review]
- `peoples-speech-sa` (The People's Speech (CC-BY-SA subset)): The People's Speech (MLCommons), CC BY-SA 4.0 share-alike subset [CC-BY-SA-4.0, approved]

## Remaining manual/download steps

- Run `python3 eval/tools/acquire_bulk.py --spec eval/acquisition/training-v1.json --dry-run --data-dir /srv/sap-eval/training-v1` on the acquisition host to check actual free space against max_disk_bytes.
- Implement or run the per-source download adapters outside CI: resume interrupted shards, verify SHA-256 checksums, skip finished shards, and stop at each source/language cap_hours and cap_bytes.
- Enable YODAS v3 French and Spanish only after the English run is checked; their sizes and caps are filled in.
- Download English, French, and Spanish first; other languages can be enabled by adding per-language size rows to the spec.
- Review the needs_review sources before export: Granary VoxPopuli CC0 audio, Loquacious CC0 components, and Fareez figshare CC0/CC-BY-4.0 mismatch.
- Screen YouTube-derived sources (YODAS v3, Granary YODAS, Loquacious YODAS component) for real therapy or medical sessions and record youtube_screen=passed on cleared index rows.
- Populate index rows with source_id, license, attribution, language, allowed_uses, transcript_type (human/automatic/machine_made), session_id/video_id, audio path/sha256, transcript text, and duration_ms; filter bad transcripts, wrong-language clips, music, and silence.
- Run the training export with the evaluation manifest, golden manifest, blocklist, and enabled languages; keep ATTRIBUTION.md and export-report.json with the trained model.
- Keep audio, transcripts, shards, and indexes under the external data directory; never commit them and never run downloads in CI.

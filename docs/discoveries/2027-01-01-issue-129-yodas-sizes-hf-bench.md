# Discoveries: YODAS sizes and benchmark audio from Hugging Face

- **English YODAS v3 is 17.5 TB, not 861 GB.** The old figure scaled 55.7 TB by 17k English
  hours. The paper counts those hours by uploader locale, but the folders use caption language.
  The Hugging Face `treesize` API gives folder sizes without downloading anything:
  en 17.52 TB, fr 1.99 TB, es 3.61 TB. Hours are still estimates, at 50.6 MB/h.
- **Granary's YODAS part was also far too small.** `espnet/yodas-granary` is 21.48 TB. At about
  192k hours that is 112 MB/h, not the 50.6 MB/h of YODAS v3. Language shares are estimated from
  row counts (40.8M en, 5.33M fr and 8.88M es of 67.6M).
- **The download plan stays at 139.57 GB, with fewer hours.** 12.65 GB of Granary holds about
  113 hours, not 250, so `cap_hours` is now 113 and planned hours drop from 3,503 to 3,092.
- **Benchmark audio doesn't need S3.** `l4_bench.py --hf-language` lets the instance stream a
  pinned shard to its own disk, which is deleted with it.
- **Captions contain markers such as `[Music]`.** `gpu-bench` fails on a recording with no text,
  so recordings are chosen by caption density before the instance starts.
- **A lost connection can look like the end of a tar file.** When it drops between two entries,
  `tarfile` stops without an error. `hf_audio.py` checks the bytes left in the response.

Validated with a local HTTP server and the real boot script with fake system commands. The
Hugging Face host was blocked where this was written, so **no live download or AWS run has been
done yet**. Shard names, metadata columns and the pinned revision were checked through the
Hugging Face API. Try `hf_audio.py plan` and `fetch` locally before the first paid run.

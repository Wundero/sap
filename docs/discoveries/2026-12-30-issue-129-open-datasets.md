# Discoveries — issue #129 bulk datasets

- **Hub redirect:** `espnet/yodas3` redirects to `espnet/yodas3.1`; the pinned revision
  `0f84863482334602de47c4bfe2ff8f0b1dd25a46` was resolved from the redirect. Its card says
  CC BY 3.0 while the Hugging Face tag says CC BY 4.0; both are auto-approved, and the spec
  records the card SPDX plus the mismatch in `license_review`.
- **Strict auto-approval leaves CC0 components `needs_review`:** the #129 policy
  auto-approves only CC-BY 3.0/4.0, CC-BY-SA 4.0, MIT, and Apache-2.0. That makes
  Granary VoxPopuli (CC0 audio), Loquacious (Common Voice CC0 component), and Fareez
  (Figshare data record CC0, although the article is CC-BY-4.0) `needs_review` even
  though CC0 is permissive. They stay configured and visible in the dry run but are
  excluded from exports until reviewed.
- **People's Speech share-alike reinstated:** the older #129 table dropped the
  share-alike part solely for CC-BY-SA. The updated policy allows CC-BY-SA 4.0, so the
  3,100 h `peoples-speech-sa` subset is a configured source and the drop table records
  the policy change. Other sources remain dropped for YouTube terms, NC terms,
  commercial terms, or paid LDC licences.
- **YODAS fr/es sizes are unmeasured:** only the ~17k-hour English figure is derivable
  from the card; French/Spanish rows stay disabled with null size until shard listings
  are inspected. Dry-run treats disabled rows as unmeasured rather than guessing.
- **No Parquet dependency:** the training index uses sharded JSONL
  (`index/part-NNNNN.jsonl`) with a schema version and SHA-256 manifest so the offline
  exporter stays stdlib-only; Parquet can replace the shard writer later without changing
  row fields or safeguards.
- **Dry-run numbers:** 21 enabled rows; approved rows plan 2,801.25 h / 95.14 GB,
  `needs_review` rows 701.8 h / 44.43 GB; total 139.57 GB, 153.53 GB with 1.1x headroom,
  below the 200 GB cap. This sandbox's root filesystem is nearly full, so the checked-in
  report omits the optional live free-space check; run with `--data-dir` on the target
  host.
- **Export safeguards are test-covered:** test/golden sessions cover same-session dev
  clips; blocklist by video ID; allowed-use narrowing/widening; needs_review licences;
  bad/empty transcript, wrong language, music, silence, YouTube screening/clinical;
  dedupe by video/LibriVox/audio hash; transcript-type filter; attribution/share-alike
  notice; shard hashing and CLI dry-run/export. No bulk download occurred and nothing
  was added to CI.
- **Remaining manual work:** network download adapters with resume/checksum/size caps,
  YODAS fr/es size inspection, licence reviews for the three `needs_review` sources,
  YouTube clinical screening, populating bulk index rows, and adding Simsamu/Fareez to
  the evaluation manifest if wanted to close evaluation gaps.

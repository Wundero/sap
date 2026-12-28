# Language-aware ROVER consensus (issue #25)

- **Model language capabilities live on `Transcriber`**: `supported_languages()` returns
  static lowercase language code lists for Qwen3-ASR (`QWEN3_LANGUAGES`, 30 languages),
  Whisper large-v3 (`WHISPER_LANGUAGES`, 99 languages), and Parakeet-TDT 0.6B v3
  (`PARAKEET_LANGUAGES`, the 25 European languages; it excludes `zh`, `hi`, and `ko`).
  `None` means unrestricted for test/custom transcribers. `ChunkedTranscriber`,
  `ProcessingPipeline`, and the evaluation `RecordingTranscriber` forward the declaration.
  `MultiModelTranscriber` skips calling a model when an explicitly requested language is
  outside its declaration, and `rover_vote_hypotheses` drops a model whose reported
  language or consensus language is outside its declaration.
- **Hypotheses are merged only within one detected language**: language labels are
  normalized to a base code (`zh-CN`/`zh` and a few aliases like `fil`/`tl` match), weighted
  language voting picks the consensus language, and only hypotheses in that language merge.
  A hypothesis with no detected language may merge only when its model declares support for
  the consensus language (unrestricted models always qualify, so `rover_vote` keeps the
  votes of unlabeled hypotheses). `rover_vote` remains as an unrestricted-capability wrapper
  around `rover_vote_hypotheses`. Evaluation rescoring maps saved `ModelKind` values to the
  same capability lists so re-voting matches production, and derives fallback words from
  saved chunk text when old captures have no word list.
- **Parakeet/Whisper services no longer default a missing `X-Language` to `en`**; missing
  or `auto` headers stay unknown, so Parakeet does not falsely report English for source
  requests without a language hint.
- **No-space text aligns per character with whitespace preserved**: words containing Han,
  kana, Thai, Lao, Khmer, Myanmar, or Tibetan characters are split into character alignment
  tokens with distributed timing and carry whether each token was glued to the previous one
  without whitespace. Voters weight the glue boundary, then regrouping keeps mixed-script
  words intact (`我用iPhone手机`, `你好hello世界`), concatenates Han/kana text, and preserves
  explicit phrase spaces in Thai/Lao (`ฉัน รัก เธอ`). Space-delimited scripts keep word-level
  alignment. This fixes Mandarin whole-sentence slots and mixed-script output such as
  `Watching 我今天感觉很焦虑`.
- **Single-model-word policy confirmed**: consensus stays inclusion-biased within the
  consensus language. A word or character proposed by only one eligible model is kept;
  tests cover word-level and character-level single-model insertions, while cross-language
  hypotheses and unsupported-language models are excluded.

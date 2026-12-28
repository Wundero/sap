# PR #97 merge with external speaker sources

- **Clean feature merge with fixture repairs**: main's speaker-source policy and API
  changes auto-merged with the QA fields, but two eval fixtures lost their
  `allowed_uses`/`excluded_by_allowed_uses` fields during the merge, and a new
  `StaticTranscriber` fixture needed the default QA utterance fields. Both were restored.
- **Validation still covers QA threshold**: the speaker-source policy field coexists with
  `qa_flag_threshold`; `TranscribePolicy::validate()` checks the QA range together with
  keyterms, prompt, find/replace, modes, and speaker-source validation.

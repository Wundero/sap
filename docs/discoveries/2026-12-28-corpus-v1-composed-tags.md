# Discoveries — corpus-v1 composed tag validation

- **Composed short items emitted an empty extra tag**: `acquire_composed` always
  emitted `tags.extra.duration = []` for short mixed recordings, which the Rust
  manifest validator rejects (`invalid extra tag "duration"`). The acquisition tool
  now omits empty extra tags, and its Python manifest validator rejects them too.
  Existing generated `corpus-v1.json` was updated to drop the empty tag before the
  end-to-end run.

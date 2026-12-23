# Transcript records

Transcripts are stored in Postgres `transcripts` as canonical JSON content with lifecycle
status `provisional`, `final`, or `superseded`. A transcript belongs to a job, a session,
or both, and may reference the audio object it describes.

- Final async transcription writes one `final` transcript and completes the work item in
  the same transaction.
- Replacing a job's final transcript marks the old row `superseded` before inserting the
  new one. A partial unique index allows at most one `final` row per job.
- `GET /v1/jobs/{job_id}` returns the latest final transcript content when one exists.
- Work-item results now reference the transcript row rather than duplicating transcript
  content.

Provisional live transcript writing and automatic replacement of provisional results by a
session's final job are not implemented yet; the schema and statuses support both.

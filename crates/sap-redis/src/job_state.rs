//! Redis hash-backed job state store (status, segments, result).

use redis::RedisResult;
use redis::aio::ConnectionManager;
use redis::cmd;
use sap_core::types::{Segment, TranscriptionRequest, TranscriptResult};

/// Persists per-job state in a Redis hash keyed `job:{job_id}`.
///
/// Fields: `status` (string), `segments` (JSON array), `result` (JSON).
pub struct JobState {
    conn: ConnectionManager,
}

impl JobState {
    /// Create a state store backed by the given connection manager.
    pub fn new(conn: ConnectionManager) -> Self {
        Self { conn }
    }

    /// Get the current status string for a job, or `None` if unset.
    pub async fn get_status(&mut self, job_id: &str) -> RedisResult<Option<String>> {
        let key = format!("job:{job_id}");
        cmd("HGET")
            .arg(&key)
            .arg("status")
            .query_async(&mut self.conn)
            .await
    }

    /// Set the status string for a job.
    pub async fn set_status(&mut self, job_id: &str, status: &str) -> RedisResult<()> {
        let key = format!("job:{job_id}");
        cmd("HSET")
            .arg(&key)
            .arg("status")
            .arg(status)
            .query_async::<_, i64>(&mut self.conn)
            .await?;
        Ok(())
    }

    /// Get all segments stored for a job (empty vec if none).
    pub async fn get_segments(&mut self, job_id: &str) -> RedisResult<Vec<Segment>> {
        let key = format!("job:{job_id}");
        let json: Option<String> = cmd("HGET")
            .arg(&key)
            .arg("segments")
            .query_async(&mut self.conn)
            .await?;
        match json {
            Some(s) => Ok(serde_json::from_str(&s).unwrap_or_default()),
            None => Ok(vec![]),
        }
    }

    /// Append segments to the job's existing segment list.
    pub async fn append_segments(
        &mut self,
        job_id: &str,
        new_segments: &[Segment],
    ) -> RedisResult<()> {
        let mut existing = self.get_segments(job_id).await?;
        existing.extend(new_segments.iter().cloned());
        let json = serde_json::to_string(&existing).expect("serialize segments");
        let key = format!("job:{job_id}");
        cmd("HSET")
            .arg(&key)
            .arg("segments")
            .arg(&json)
            .query_async::<_, i64>(&mut self.conn)
            .await?;
        Ok(())
    }

    /// Store the final transcript result for a job.
    pub async fn set_result(&mut self, job_id: &str, result: &TranscriptResult) -> RedisResult<()> {
        let key = format!("job:{job_id}");
        let json = serde_json::to_string(result).expect("serialize result");
        cmd("HSET")
            .arg(&key)
            .arg("result")
            .arg(&json)
            .query_async::<_, i64>(&mut self.conn)
            .await?;
        Ok(())
    }

    /// Store the creation timestamp for a job as an ISO 8601 string.
    pub async fn set_created_at(
        &mut self,
        job_id: &str,
        datetime: chrono::DateTime<chrono::Utc>,
    ) -> RedisResult<()> {
        let key = format!("job:{job_id}");
        cmd("HSET")
            .arg(&key)
            .arg("created_at")
            .arg(datetime.to_rfc3339())
            .query_async::<_, i64>(&mut self.conn)
            .await?;
        Ok(())
    }

    /// Store the serialized transcription request JSON for a job.
    pub async fn set_request_json(
        &mut self,
        job_id: &str,
        request: &TranscriptionRequest,
    ) -> RedisResult<()> {
        let key = format!("job:{job_id}");
        let json = serde_json::to_string(request).expect("serialize TranscriptionRequest");
        cmd("HSET")
            .arg(&key)
            .arg("request_json")
            .arg(&json)
            .query_async::<_, i64>(&mut self.conn)
            .await?;
        Ok(())
    }

    /// Store the webhook URL string for a job.
    pub async fn set_webhook_url(&mut self, job_id: &str, url: &str) -> RedisResult<()> {
        let key = format!("job:{job_id}");
        cmd("HSET")
            .arg(&key)
            .arg("webhook_url")
            .arg(url)
            .query_async::<_, i64>(&mut self.conn)
            .await?;
        Ok(())
    }

    /// Retrieve the stored transcript result, or `None` if unset.
    pub async fn get_result(&mut self, job_id: &str) -> RedisResult<Option<TranscriptResult>> {
        let key = format!("job:{job_id}");
        let json: Option<String> = cmd("HGET")
            .arg(&key)
            .arg("result")
            .query_async(&mut self.conn)
            .await?;
        match json {
            Some(s) => Ok(Some(serde_json::from_str(&s).expect("deserialize result"))),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use sap_core::types::{JobId, SpeakerCluster, TranscriptionRequest};

    async fn get_test_conn() -> ConnectionManager {
        let client = redis::Client::open("redis://127.0.0.1:6379/").unwrap();
        client.get_connection_manager().await.unwrap()
    }

    fn test_segment(text: &str) -> Segment {
        Segment {
            start: 0.0,
            end: 1.0,
            speaker: SpeakerCluster {
                cluster_id: "spk_0".into(),
                label: None,
                confidence: None,
            },
            language: "en".into(),
            text: text.into(),
            confidence: 0.9,
            escalated: false,
            agreement_score: None,
            flagged_for_review: false,
            hypotheses: None,
        }
    }

    #[tokio::test]
    async fn set_and_get_status() {
        let job_id = uuid::Uuid::new_v4().to_string();
        let mut conn = get_test_conn().await;
        let mut state = JobState::new(conn.clone());

        let before = state.get_status(&job_id).await.expect("get before");
        assert!(before.is_none(), "no status initially");

        state.set_status(&job_id, "processing").await.expect("set");
        let after = state.get_status(&job_id).await.expect("get after");
        assert_eq!(after.as_deref(), Some("processing"));

        let _: () = cmd("DEL")
            .arg(format!("job:{job_id}"))
            .query_async(&mut conn)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn append_and_get_segments() {
        let job_id = uuid::Uuid::new_v4().to_string();
        let mut conn = get_test_conn().await;
        let mut state = JobState::new(conn.clone());

        let initial = state.get_segments(&job_id).await.expect("get initial");
        assert!(initial.is_empty(), "no segments initially");

        state
            .append_segments(&job_id, &[test_segment("first")])
            .await
            .expect("append 1");
        state
            .append_segments(&job_id, &[test_segment("second")])
            .await
            .expect("append 2");

        let segments = state.get_segments(&job_id).await.expect("get segments");
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].text, "first");
        assert_eq!(segments[1].text, "second");

        let _: () = cmd("DEL")
            .arg(format!("job:{job_id}"))
            .query_async(&mut conn)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn set_and_get_result() {
        let job_id = uuid::Uuid::new_v4().to_string();
        let mut conn = get_test_conn().await;
        let mut state = JobState::new(conn.clone());

        let result = TranscriptResult {
            job_id: JobId::new(),
            segments: vec![test_segment("done")],
            dominant_language: Some("en".into()),
            duration_seconds: 1.0,
            completed_at: Utc::now(),
        };

        state
            .set_result(&job_id, &result)
            .await
            .expect("set result");
        let got = state.get_result(&job_id).await.expect("get result");
        let got = got.expect("result present");
        assert_eq!(got.segments.len(), 1);
        assert_eq!(got.dominant_language, Some("en".into()));

        let _: () = cmd("DEL")
            .arg(format!("job:{job_id}"))
            .query_async(&mut conn)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn set_and_get_created_at() {
        let job_id = uuid::Uuid::new_v4().to_string();
        let mut conn = get_test_conn().await;
        let mut state = JobState::new(conn.clone());

        let now = Utc::now();
        state
            .set_created_at(&job_id, now)
            .await
            .expect("set created_at");

        let stored: Option<String> = cmd("HGET")
            .arg(format!("job:{job_id}"))
            .arg("created_at")
            .query_async(&mut conn)
            .await
            .expect("hget created_at");
        let stored = stored.expect("created_at present");
        let parsed = stored
            .parse::<chrono::DateTime<chrono::Utc>>()
            .expect("stored ISO 8601 parses");
        assert!((parsed - now).num_seconds().abs() <= 1, "timestamp round-trips");

        let _: () = cmd("DEL")
            .arg(format!("job:{job_id}"))
            .query_async(&mut conn)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn set_and_get_request_json() {
        let job_id = uuid::Uuid::new_v4().to_string();
        let mut conn = get_test_conn().await;
        let mut state = JobState::new(conn.clone());

        let request = TranscriptionRequest {
            audio_path: "/tmp/audio.wav".into(),
            num_speakers: Some(2),
            keyterms: Some(vec!["meeting".into()]),
            language: Some("en".into()),
            webhook_url: Some("https://example.com/hook".into()),
        };
        state
            .set_request_json(&job_id, &request)
            .await
            .expect("set request_json");

        let stored: Option<String> = cmd("HGET")
            .arg(format!("job:{job_id}"))
            .arg("request_json")
            .query_async(&mut conn)
            .await
            .expect("hget request_json");
        let stored = stored.expect("request_json present");
        let deserialized: TranscriptionRequest =
            serde_json::from_str(&stored).expect("deserialize request_json");
        assert_eq!(deserialized, request);

        let _: () = cmd("DEL")
            .arg(format!("job:{job_id}"))
            .query_async(&mut conn)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn set_and_get_webhook_url() {
        let job_id = uuid::Uuid::new_v4().to_string();
        let mut conn = get_test_conn().await;
        let mut state = JobState::new(conn.clone());

        let url = "https://example.com/hook";
        state
            .set_webhook_url(&job_id, url)
            .await
            .expect("set webhook_url");

        let stored: Option<String> = cmd("HGET")
            .arg(format!("job:{job_id}"))
            .arg("webhook_url")
            .query_async(&mut conn)
            .await
            .expect("hget webhook_url");
        assert_eq!(stored.as_deref(), Some(url));

        let _: () = cmd("DEL")
            .arg(format!("job:{job_id}"))
            .query_async(&mut conn)
            .await
            .unwrap();
    }
}

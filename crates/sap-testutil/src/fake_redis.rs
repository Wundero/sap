use sap_core::types::JobId;
use std::collections::HashMap;
use std::sync::Mutex;

/// In-memory fake Redis for unit testing without a real Redis server.
pub struct FakeRedisClient {
    streams: Mutex<HashMap<String, Vec<(String, String)>>>,
    hashes: Mutex<HashMap<String, HashMap<String, String>>>,
    next_id: Mutex<u64>,
}

impl FakeRedisClient {
    pub fn new() -> Self {
        Self {
            streams: Mutex::new(HashMap::new()),
            hashes: Mutex::new(HashMap::new()),
            next_id: Mutex::new(1),
        }
    }

    /// Enqueue a payload into a stream. Returns the auto-generated message ID.
    pub fn enqueue<T: serde::Serialize>(
        &self,
        stream_key: &str,
        payload: &T,
    ) -> Result<String, String> {
        let data = serde_json::to_string(payload).map_err(|e| e.to_string())?;
        let mut next = self.next_id.lock().unwrap();
        let id = format!("{}", *next);
        *next += 1;
        self.streams
            .lock()
            .unwrap()
            .entry(stream_key.to_string())
            .or_default()
            .push((id.clone(), data));
        Ok(id)
    }

    /// Read and remove the next message from a stream (FIFO). Returns None if empty.
    pub fn read_next(&self, stream_key: &str) -> Option<(String, String)> {
        let mut streams = self.streams.lock().unwrap();
        let list = streams.get_mut(stream_key)?;
        if list.is_empty() {
            None
        } else {
            Some(list.remove(0))
        }
    }

    /// Set a hash field.
    pub fn hset(&self, key: &str, field: &str, value: &str) -> Result<(), String> {
        self.hashes
            .lock()
            .unwrap()
            .entry(key.to_string())
            .or_default()
            .insert(field.to_string(), value.to_string());
        Ok(())
    }

    /// Get a hash field. Returns None if key or field doesn't exist.
    pub fn hget(&self, key: &str, field: &str) -> Option<String> {
        self.hashes.lock().unwrap().get(key)?.get(field).cloned()
    }

    /// Get job status from the job hash.
    pub fn get_job_status(&self, job_id: &JobId) -> Option<String> {
        let key = format!("job:{}", job_id);
        self.hget(&key, "status")
    }

    /// Set job status in the job hash.
    pub fn set_job_status(&self, job_id: &JobId, status: &str) -> Result<(), String> {
        let key = format!("job:{}", job_id);
        self.hset(&key, "status", status)
    }

    /// Get the number of messages in a stream.
    pub fn stream_len(&self, stream_key: &str) -> usize {
        self.streams
            .lock()
            .unwrap()
            .get(stream_key)
            .map(|v| v.len())
            .unwrap_or(0)
    }
}

impl Default for FakeRedisClient {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sap_core::types::JobId;

    #[test]
    fn enqueue_read_roundtrip() {
        let client = FakeRedisClient::new();
        let payload = serde_json::json!({"hello": "world"});
        let id = client.enqueue("test:stream", &payload).unwrap();
        let (got_id, got_data) = client.read_next("test:stream").unwrap();
        assert_eq!(id, got_id);
        assert_eq!(got_data, serde_json::to_string(&payload).unwrap());
    }

    #[test]
    fn read_empty_returns_none() {
        let client = FakeRedisClient::new();
        assert!(client.read_next("nonexistent:stream").is_none());
    }

    #[test]
    fn hset_hget_roundtrip() {
        let client = FakeRedisClient::new();
        client.hset("hash:test", "field1", "value1").unwrap();
        let val = client.hget("hash:test", "field1");
        assert_eq!(val, Some("value1".to_string()));
    }

    #[test]
    fn job_status_accessors() {
        let client = FakeRedisClient::new();
        let job_id = JobId::new();
        client.set_job_status(&job_id, "running").unwrap();
        let status = client.get_job_status(&job_id);
        assert_eq!(status, Some("running".to_string()));
    }

    #[test]
    fn fifo_ordering() {
        let client = FakeRedisClient::new();
        client.enqueue("fifo:stream", &"A").unwrap();
        client.enqueue("fifo:stream", &"B").unwrap();
        let (_, data_a) = client.read_next("fifo:stream").unwrap();
        let (_, data_b) = client.read_next("fifo:stream").unwrap();
        assert_eq!(data_a, "\"A\"");
        assert_eq!(data_b, "\"B\"");
    }

    #[test]
    fn stream_len() {
        let client = FakeRedisClient::new();
        client.enqueue("len:stream", &1).unwrap();
        client.enqueue("len:stream", &2).unwrap();
        client.enqueue("len:stream", &3).unwrap();
        assert_eq!(client.stream_len("len:stream"), 3);
        client.read_next("len:stream");
        assert_eq!(client.stream_len("len:stream"), 2);
    }
}

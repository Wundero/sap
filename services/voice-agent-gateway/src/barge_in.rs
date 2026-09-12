//! Barge-in detection (VAD) and the TTS cancellation hook.
//!
//! While agent audio is playing, the same always-running VAD detects user
//! speech onset and reports it immediately so the admin can interrupt its
//! agent — optionally also proactively cancelling the in-flight TTS stream
//! (PRD §5, §5.3).

use earshot::Detector;

/// Frame size in samples expected by the underlying VAD (16 ms @ 16 kHz).
pub const VAD_FRAME_SIZE: usize = 256;
/// Voice activity threshold: frame scores above this are speech.
pub const VAD_SPEECH_THRESHOLD: f32 = 0.5;

/// Onset-edge VAD for barge-in.
pub struct BargeInDetector {
    detector: Detector,
    /// Incomplete sample tail carried across calls.
    pending: Vec<f32>,
    /// Whether the stream is currently in speech.
    speaking: bool,
}

impl Default for BargeInDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl BargeInDetector {
    /// Create a detector in the silence state.
    #[must_use]
    pub fn new() -> Self {
        Self {
            detector: Detector::default(),
            pending: Vec::new(),
            speaking: false,
        }
    }

    /// Feed 16 kHz mono f32 PCM.
    ///
    /// Returns `true` on a speech ONSET edge (silence/none → speech) only;
    /// sustained speech returns `false`. Incomplete frame tails are carried
    /// over to the next call.
    #[must_use]
    pub fn process(&mut self, samples: &[f32]) -> bool {
        let mut work = std::mem::take(&mut self.pending);
        work.extend_from_slice(samples);
        let complete_frames = work.len() / VAD_FRAME_SIZE;
        let mut onset = false;
        for index in 0..complete_frames {
            let frame = &work[index * VAD_FRAME_SIZE..(index + 1) * VAD_FRAME_SIZE];
            let score = self.detector.predict_f32(frame);
            let is_speech = score > VAD_SPEECH_THRESHOLD;
            if is_speech && !self.speaking {
                onset = true;
            }
            self.speaking = is_speech;
        }
        self.pending = work[complete_frames * VAD_FRAME_SIZE..].to_vec();
        onset
    }

    /// Reset the VAD and state machine back to silence.
    pub fn reset(&mut self) {
        self.detector.reset();
        self.pending.clear();
        self.speaking = false;
    }
}

/// Outcome of a TTS cancellation request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TtsCancelOutcome {
    /// The stream was in flight and has been cancelled (`200`).
    Cancelled,
    /// No in-flight stream with that id (`404`).
    NotInFlight,
    /// Any other status or a transport error.
    Failed,
}

/// Cancel an in-flight TTS stream via `POST {base}/v1/tts/stream/{id}/cancel`.
///
/// `200` → [`TtsCancelOutcome::Cancelled`], `404` →
/// [`TtsCancelOutcome::NotInFlight`], anything else (or a transport error) →
/// [`TtsCancelOutcome::Failed`].
pub async fn cancel_tts(
    http: &reqwest::Client,
    tts_gateway_url: &str,
    tts_request_id: &str,
) -> TtsCancelOutcome {
    let url = format!("{tts_gateway_url}/v1/tts/stream/{tts_request_id}/cancel");
    match http.post(url).send().await {
        Ok(resp) => match resp.status().as_u16() {
            200 => TtsCancelOutcome::Cancelled,
            404 => TtsCancelOutcome::NotInFlight,
            _ => TtsCancelOutcome::Failed,
        },
        Err(_) => TtsCancelOutcome::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_RATE: usize = 16000;
    const CHUNK: usize = SAMPLE_RATE / 10;

    /// Sawtooth speech proxy: sweeps the VAD above threshold immediately and
    /// sustains a stable plateau (sine waves cross threshold too late).
    fn speech_wave(samples: usize) -> Vec<f32> {
        (0..samples)
            .map(|index| {
                let position = index as f32;
                let phase = (240.0 * position / SAMPLE_RATE as f32) % 1.0;
                0.5 * (2.0 * phase - 1.0)
            })
            .collect()
    }

    fn silence_wave(samples: usize) -> Vec<f32> {
        vec![0.0; samples]
    }

    #[test]
    fn silence_does_not_trigger_onset() {
        let mut detector = BargeInDetector::new();
        assert!(!detector.process(&silence_wave(CHUNK)));
        assert!(!detector.process(&silence_wave(CHUNK)));
    }

    #[test]
    fn speech_onset_fires_once() {
        let mut detector = BargeInDetector::new();
        assert!(detector.process(&speech_wave(CHUNK)));
        // Sustained speech returns false after the first onset.
        assert!(!detector.process(&speech_wave(CHUNK)));
        assert!(!detector.process(&speech_wave(CHUNK)));
    }

    #[test]
    fn reset_restores_onset() {
        let mut detector = BargeInDetector::new();
        assert!(detector.process(&speech_wave(CHUNK)));
        detector.reset();
        assert!(detector.process(&speech_wave(CHUNK)));
    }

    #[tokio::test]
    async fn cancel_tts_200_returns_cancelled() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/tts/stream/req-1/cancel"))
            .respond_with(wiremock::ResponseTemplate::new(200))
            .mount(&server)
            .await;

        let client = reqwest::Client::new();
        let outcome = cancel_tts(&client, &server.uri(), "req-1").await;
        assert_eq!(outcome, TtsCancelOutcome::Cancelled);
    }

    #[tokio::test]
    async fn cancel_tts_404_returns_not_in_flight() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/tts/stream/req-2/cancel"))
            .respond_with(wiremock::ResponseTemplate::new(404))
            .mount(&server)
            .await;

        let client = reqwest::Client::new();
        let outcome = cancel_tts(&client, &server.uri(), "req-2").await;
        assert_eq!(outcome, TtsCancelOutcome::NotInFlight);
    }

    #[tokio::test]
    async fn cancel_tts_500_returns_failed() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/tts/stream/req-3/cancel"))
            .respond_with(wiremock::ResponseTemplate::new(500))
            .mount(&server)
            .await;

        let client = reqwest::Client::new();
        let outcome = cancel_tts(&client, &server.uri(), "req-3").await;
        assert_eq!(outcome, TtsCancelOutcome::Failed);
    }
}

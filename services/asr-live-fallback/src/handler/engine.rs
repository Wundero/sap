//! Live recognition engine abstraction and implementations.

use std::time::Instant;

use sherpa_onnx::{OnlineRecognizer, OnlineRecognizerConfig};

use super::event::LiveTextEvent;
use super::stream::{MockLiveStream, SherpaLiveStream};

/// Engine that can create and decode live recognition streams.
pub trait LiveEngine: Send + Sync {
    /// Create a new recognition stream.
    fn create_stream(&self) -> Result<Box<dyn super::LiveStream>, String>;

    /// Decode an audio chunk and return any text events.
    fn decode_chunk(
        &self,
        stream: &mut dyn super::LiveStream,
        samples: &[f32],
        sample_rate: i32,
    ) -> Result<Vec<LiveTextEvent>, String>;

    /// Signal end of stream and return final text events.
    fn end_stream(&self, stream: &mut dyn super::LiveStream) -> Result<Vec<LiveTextEvent>, String>;
}

/// Sherpa-onnx based live recognition engine.
///
/// Stores a recognizer configuration and creates a fresh [`OnlineRecognizer`]
/// plus stream for every connection so that each WebSocket session is fully
/// isolated.
pub struct SherpaLiveEngine {
    config: OnlineRecognizerConfig,
}

impl SherpaLiveEngine {
    /// Create a new engine from an existing recognizer configuration.
    pub fn new(config: OnlineRecognizerConfig) -> Self {
        Self { config }
    }
}

impl LiveEngine for SherpaLiveEngine {
    fn create_stream(&self) -> Result<Box<dyn super::LiveStream>, String> {
        let recognizer = OnlineRecognizer::create(&self.config)
            .ok_or_else(|| "failed to create OnlineRecognizer".to_string())?;
        let stream = recognizer.create_stream();
        Ok(Box::new(SherpaLiveStream {
            stream,
            recognizer,
            run_id: uuid::Uuid::new_v4().to_string(),
        }))
    }

    fn decode_chunk(
        &self,
        stream: &mut dyn super::LiveStream,
        samples: &[f32],
        sample_rate: i32,
    ) -> Result<Vec<LiveTextEvent>, String> {
        let sherpa = stream
            .as_any_mut()
            .downcast_mut::<SherpaLiveStream>()
            .ok_or_else(|| "stream type mismatch".to_string())?;
        let run_id = sherpa.run_id.clone();

        let start = Instant::now();
        sherpa.stream.accept_waveform(sample_rate, samples);
        sherpa.recognizer.decode(&sherpa.stream);

        let mut events = Vec::new();
        if sherpa.recognizer.is_endpoint(&sherpa.stream) {
            if let Some(result) = sherpa.recognizer.get_result(&sherpa.stream) {
                events.push(LiveTextEvent::final_text(
                    result.text,
                    result.start_time.map(f64::from).unwrap_or(0.0),
                ));
            }
            events.push(LiveTextEvent::turn_end());
            sherpa.recognizer.reset(&sherpa.stream);
        } else if sherpa.recognizer.is_ready(&sherpa.stream)
            && let Some(result) = sherpa.recognizer.get_result(&sherpa.stream)
        {
            events.push(LiveTextEvent::partial_text(
                result.text,
                result.start_time.map(f64::from).unwrap_or(0.0),
            ));
        }

        let elapsed = start.elapsed();
        let audio_seconds = samples.len() as f64 / f64::from(sample_rate);
        let audio_bytes = (samples.len() * 2) as u64;
        sap_otel::usage_meter().record_model(
            &run_id,
            &sap_otel::UsageContext::default(),
            "funasr-mlt-nano",
            "",
            audio_seconds,
            audio_bytes,
            elapsed,
        );

        Ok(events)
    }

    fn end_stream(&self, stream: &mut dyn super::LiveStream) -> Result<Vec<LiveTextEvent>, String> {
        let sherpa = stream
            .as_any_mut()
            .downcast_mut::<SherpaLiveStream>()
            .ok_or_else(|| "stream type mismatch".to_string())?;

        sherpa.stream.input_finished();
        sherpa.recognizer.decode(&sherpa.stream);

        let mut events = Vec::new();
        if let Some(result) = sherpa.recognizer.get_result(&sherpa.stream) {
            events.push(LiveTextEvent::final_text(
                result.text,
                result.start_time.map(f64::from).unwrap_or(0.0),
            ));
        }
        events.push(LiveTextEvent::turn_end());
        Ok(events)
    }
}

/// Mock engine for tests that returns deterministic events.
pub struct MockLiveEngine;

impl LiveEngine for MockLiveEngine {
    fn create_stream(&self) -> Result<Box<dyn super::LiveStream>, String> {
        Ok(Box::new(MockLiveStream::new()))
    }

    fn decode_chunk(
        &self,
        _stream: &mut dyn super::LiveStream,
        samples: &[f32],
        _sample_rate: i32,
    ) -> Result<Vec<LiveTextEvent>, String> {
        if samples.is_empty() {
            Ok(Vec::new())
        } else {
            Ok(vec![LiveTextEvent::partial_text("mock partial", 0.0)])
        }
    }

    fn end_stream(
        &self,
        _stream: &mut dyn super::LiveStream,
    ) -> Result<Vec<LiveTextEvent>, String> {
        Ok(vec![
            LiveTextEvent::final_text("mock final", 0.0),
            LiveTextEvent::turn_end(),
        ])
    }
}

#[cfg(test)]
#[allow(clippy::wildcard_imports)]
mod tests {
    use super::*;

    #[test]
    fn mock_engine_create_and_decode() {
        let engine = MockLiveEngine;
        let mut stream = engine.create_stream().expect("create stream");
        let events = engine
            .decode_chunk(&mut *stream, &[0.0_f32, 0.0_f32], 16_000)
            .expect("decode chunk");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, "PartialText");
        assert_eq!(events[0].text, "mock partial");
    }

    #[test]
    fn mock_engine_end_stream() {
        let engine = MockLiveEngine;
        let mut stream = engine.create_stream().expect("create stream");
        let events = engine.end_stream(&mut *stream).expect("end stream");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event_type, "FinalText");
        assert_eq!(events[0].text, "mock final");
        assert_eq!(events[1].event_type, "TurnEnd");
    }
}

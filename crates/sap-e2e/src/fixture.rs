//! Deterministic long-session audio fixtures.

/// Default duration for the synthetic long-session fixture: one hour.
pub const DEFAULT_DURATION_SECONDS: u64 = 3600;
/// Sample rate used by the fixture and all fake model handlers.
pub const SAMPLE_RATE: u32 = 16_000;
/// Frequency used for the first synthetic speaker.
pub const VOICE_A_HZ: f32 = 220.0;
/// Frequency used for the second synthetic speaker.
pub const VOICE_B_HZ: f32 = 440.0;

const AMPLITUDE: i16 = 18_000;

/// One of the two synthetic speakers in the fixture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Voice {
    /// First speaker, identified by the lower tone.
    A,
    /// Second speaker, identified by the higher tone.
    B,
}

impl Voice {
    /// Returns the fake ASR word for this speaker.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::A => "alpha",
            Self::B => "beta",
        }
    }

    /// Returns the fake diarization speaker label for this speaker.
    #[must_use]
    pub const fn speaker_id(self) -> &'static str {
        match self {
            Self::A => "speaker_00",
            Self::B => "speaker_01",
        }
    }

    /// Returns the deterministic two-dimensional fake embedding.
    #[must_use]
    pub const fn embedding(self) -> [f32; 2] {
        match self {
            Self::A => [1.0, 0.0],
            Self::B => [0.0, 1.0],
        }
    }

    /// Returns the synthetic voice frequency in hertz.
    #[must_use]
    pub const fn frequency(self) -> f32 {
        match self {
            Self::A => VOICE_A_HZ,
            Self::B => VOICE_B_HZ,
        }
    }
}

/// One scheduled speech segment in the synthetic session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpeechSegment {
    /// Inclusive start offset in seconds.
    pub start_seconds: u64,
    /// Exclusive end offset in seconds.
    pub end_seconds: u64,
    /// Synthetic speaker for the segment.
    pub voice: Voice,
}

/// Builds the dialogue schedule: alternating two-speaker exchanges with long
/// silences and a short final utterance in the trailing window.
#[must_use]
pub fn dialogue_segments(duration_seconds: u64) -> Vec<SpeechSegment> {
    let mut segments = Vec::new();
    if duration_seconds >= 30 {
        segments.push(SpeechSegment {
            start_seconds: 10,
            end_seconds: 16,
            voice: Voice::A,
        });
        segments.push(SpeechSegment {
            start_seconds: 17,
            end_seconds: 23,
            voice: Voice::B,
        });
    }
    let mut last_end = segments.last().map_or(0, |segment| segment.end_seconds);
    let mut start = 300;
    while start + 13 < duration_seconds.saturating_sub(12) {
        segments.push(SpeechSegment {
            start_seconds: start,
            end_seconds: start + 6,
            voice: Voice::A,
        });
        segments.push(SpeechSegment {
            start_seconds: start + 7,
            end_seconds: start + 13,
            voice: Voice::B,
        });
        last_end = start + 13;
        start += 300;
    }
    let trailing_start = duration_seconds.saturating_sub(6);
    if trailing_start >= last_end.saturating_add(30) && trailing_start + 4 <= duration_seconds {
        segments.push(SpeechSegment {
            start_seconds: trailing_start,
            end_seconds: trailing_start + 4,
            voice: Voice::A,
        });
    }
    segments
}

/// Generated WebM/Opus session and matching speaker enrollment samples.
pub struct GeneratedSession {
    /// Raw WebM/Opus session bytes.
    pub webm: Vec<u8>,
    /// WAV enrollment sample for speaker A.
    pub speaker_a_wav: Vec<u8>,
    /// WAV enrollment sample for speaker B.
    pub speaker_b_wav: Vec<u8>,
}

/// Generates the synthetic two-speaker WebM/Opus session with ffmpeg/libopus.
///
/// # Errors
///
/// Returns an error if ffmpeg is unavailable, fails, or produces no audio.
pub async fn generate_session(duration_seconds: u64) -> Result<GeneratedSession, String> {
    if duration_seconds == 0 {
        return Err("duration must be positive".into());
    }
    let segments = dialogue_segments(duration_seconds);
    let seconds = usize::try_from(duration_seconds).map_err(|error| error.to_string())?;
    let mut schedule = vec![None; seconds];
    for segment in &segments {
        for second in segment.start_seconds..segment.end_seconds.min(duration_seconds) {
            if let Some(slot) = schedule.get_mut(second as usize) {
                *slot = Some(segment.voice);
            }
        }
    }
    let one_second = |voice: Voice| -> Vec<u8> {
        let samples = tone_samples(voice.frequency(), SAMPLE_RATE, 1.0);
        samples
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect()
    };
    let voice_a = one_second(Voice::A);
    let voice_b = one_second(Voice::B);
    let silence = vec![0_u8; usize::try_from(SAMPLE_RATE * 2).unwrap_or(32_000)];

    let mut child = tokio::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "s16le",
            "-ar",
            "16000",
            "-ac",
            "1",
            "-i",
            "pipe:0",
            "-c:a",
            "libopus",
            "-b:a",
            "24k",
            "-f",
            "webm",
            "pipe:1",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("cannot start ffmpeg (is it installed?): {error}"))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "ffmpeg stdin was not piped".to_owned())?;
    let writer = tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        for voice in schedule {
            let bytes = match voice {
                Some(Voice::A) => &voice_a,
                Some(Voice::B) => &voice_b,
                None => &silence,
            };
            stdin.write_all(bytes).await?;
        }
        stdin.shutdown().await
    });
    let output = child
        .wait_with_output()
        .await
        .map_err(|error| format!("ffmpeg wait failed: {error}"))?;
    let write_result = writer
        .await
        .map_err(|error| format!("ffmpeg writer task failed: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "ffmpeg WebM/Opus encode failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    if let Err(error) = write_result
        && error.kind() != std::io::ErrorKind::BrokenPipe
    {
        return Err(format!("ffmpeg stdin write failed: {error}"));
    }
    if output.stdout.is_empty() {
        return Err("ffmpeg produced no WebM audio".into());
    }
    Ok(GeneratedSession {
        webm: output.stdout,
        speaker_a_wav: speaker_sample(Voice::A)?,
        speaker_b_wav: speaker_sample(Voice::B)?,
    })
}

fn speaker_sample(voice: Voice) -> Result<Vec<u8>, String> {
    let samples = tone_samples(voice.frequency(), SAMPLE_RATE, 3.0);
    sap_processing::pcm16k_to_wav(&samples).map_err(|error| error.to_string())
}

fn tone_samples(frequency: f32, sample_rate: u32, duration: f32) -> Vec<i16> {
    let count = (sample_rate as f32 * duration) as usize;
    (0..count)
        .map(|index| {
            let time = index as f32 / sample_rate as f32;
            let sample = (2.0 * std::f32::consts::PI * frequency * time).sin();
            (sample * f32::from(AMPLITUDE)) as i16
        })
        .collect()
}

/// Converts seconds to milliseconds without floating-point multiplication.
#[must_use]
pub fn seconds_to_ms(seconds: u64) -> u64 {
    seconds.saturating_mul(1000)
}

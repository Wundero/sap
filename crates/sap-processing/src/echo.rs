//! Post-transcription detection of remote-track echo on a declared local track.

use sap_domain::{EchoInfo, Transcript};
use serde::{Deserialize, Serialize};

const SAMPLE_RATE: usize = 16_000;
const FRAME_MS: usize = 20;
const FRAME_SAMPLES: usize = SAMPLE_RATE * FRAME_MS / 1000;
const MAX_DELAY_MS_CAP: u64 = 5_000;
const MAX_TEXT_WINDOW_MS_CAP: u64 = 10_000;
const SILENCE_DBFS: f32 = -60.0;
const MIN_ALIGNED_MS: u64 = 100;
const MIN_ALIGNED_FRAMES: usize = (MIN_ALIGNED_MS as usize).div_ceil(FRAME_MS);
const ENVELOPE_FLOOR: f64 = 1e-5;

/// Conservative thresholds for deciding that a local utterance is speaker echo.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EchoConfig {
    /// Maximum remote-to-local delay searched, in milliseconds.
    pub max_delay_ms: u64,
    /// Maximum local-minus-remote loudness for echo, in dB (must be `<= 0`).
    pub max_level_db: f32,
    /// Maximum fraction of local envelope energy not explained by delayed remote audio.
    pub max_residual_ratio: f32,
    /// Minimum centered log-envelope correlation between local and delayed remote audio.
    pub min_envelope_correlation: f32,
    /// Minimum token similarity between local text and overlapping remote text.
    pub min_text_similarity: f32,
    /// Allowed timing slack when matching text to the aligned remote track, in milliseconds.
    pub text_window_ms: u64,
}

impl Default for EchoConfig {
    fn default() -> Self {
        Self {
            max_delay_ms: 500,
            max_level_db: -10.0,
            max_residual_ratio: 0.25,
            min_envelope_correlation: 0.7,
            min_text_similarity: 0.8,
            text_window_ms: 1_000,
        }
    }
}

impl EchoConfig {
    /// Validates conservative echo thresholds.
    ///
    /// # Errors
    ///
    /// Returns a generic message when any threshold is non-finite or out of range.
    pub fn validate(&self) -> Result<(), String> {
        if self.max_delay_ms > MAX_DELAY_MS_CAP {
            return Err(format!(
                "echo_max_delay_ms must be between 0 and {MAX_DELAY_MS_CAP}"
            ));
        }
        if !self.max_level_db.is_finite() || !(-60.0..=0.0).contains(&self.max_level_db) {
            return Err("echo_max_level_db must be between -60 and 0".into());
        }
        if !self.max_residual_ratio.is_finite() || !(0.0..=1.0).contains(&self.max_residual_ratio) {
            return Err("echo_max_residual_ratio must be between 0 and 1".into());
        }
        if !self.min_envelope_correlation.is_finite()
            || !(0.0..=1.0).contains(&self.min_envelope_correlation)
        {
            return Err("echo_min_envelope_correlation must be between 0 and 1".into());
        }
        if !self.min_text_similarity.is_finite() || !(0.0..=1.0).contains(&self.min_text_similarity)
        {
            return Err("echo_min_text_similarity must be between 0 and 1".into());
        }
        if self.text_window_ms > MAX_TEXT_WINDOW_MS_CAP {
            return Err(format!(
                "echo_text_window_ms must be between 0 and {MAX_TEXT_WINDOW_MS_CAP}"
            ));
        }
        Ok(())
    }
}

/// Counts of utterances and words marked as echo during one pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EchoReport {
    /// Local utterances marked as echo.
    pub marked_utterances: usize,
    /// Words in marked utterances.
    pub marked_words: usize,
}

/// Marks local utterances as echo only when audio and text evidence both agree.
///
/// Existing marks are cleared first so a rerun starts from the current transcripts.
/// Utterances shorter than 100 ms or truncated by the decoded remote track are kept.
/// Delay search only considers offsets that fit inside the utterance window, so an
/// utterance timestamped at `t = 0` can only match at zero delay and is kept when unsure.
pub fn mark_echo_utterances(
    local: &mut Transcript,
    remote: &Transcript,
    local_pcm: &[i16],
    remote_pcm: &[i16],
    config: &EchoConfig,
) -> EchoReport {
    let local_frames = frame_rms(local_pcm);
    let remote_frames = frame_rms(remote_pcm);
    let max_delay_frames = usize::try_from(config.max_delay_ms / FRAME_MS as u64).unwrap_or(0);
    let mut report = EchoReport::default();
    for utterance in &mut local.utterances {
        utterance.echo = None;
        let local_start =
            usize::try_from(utterance.start_ms / FRAME_MS as u64).unwrap_or(usize::MAX);
        let local_end =
            usize::try_from(utterance.end_ms.div_ceil(FRAME_MS as u64)).unwrap_or(usize::MAX);
        let Some(fit) = best_fit(
            &local_frames,
            &remote_frames,
            local_start,
            local_end,
            max_delay_frames,
        ) else {
            continue;
        };
        if fit.residual_ratio > config.max_residual_ratio
            || fit.level_db > config.max_level_db
            || fit.envelope_correlation < config.min_envelope_correlation
        {
            continue;
        }
        let text_similarity = remote_text_similarity(
            &utterance.text,
            utterance.start_ms,
            utterance.end_ms,
            remote,
            fit.delay_ms,
            config.text_window_ms,
        );
        if text_similarity < config.min_text_similarity {
            continue;
        }
        let reason = format!(
            "matches delayed remote track audio and text ({} ms delay, {:.1} dB)",
            fit.delay_ms, fit.level_db
        );
        utterance.echo = Some(EchoInfo {
            reason,
            delay_ms: fit.delay_ms,
            level_db: fit.level_db,
            residual_ratio: fit.residual_ratio,
            text_similarity,
        });
        report.marked_utterances += 1;
        let words = if utterance.words.is_empty() {
            tokens(&utterance.text).len()
        } else {
            utterance.words.len()
        };
        report.marked_words += words;
    }
    report
}

struct AudioFit {
    delay_ms: i64,
    level_db: f32,
    residual_ratio: f32,
    envelope_correlation: f32,
}

fn frame_rms(pcm: &[i16]) -> Vec<f32> {
    let scale = f64::from(i16::MAX);
    pcm.chunks(FRAME_SAMPLES)
        .map(|chunk| {
            let sum: f64 = chunk
                .iter()
                .map(|sample| {
                    let value = f64::from(*sample) / scale;
                    value * value
                })
                .sum();
            #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
            {
                (sum / chunk.len() as f64).sqrt() as f32
            }
        })
        .collect()
}

fn best_fit(
    local: &[f32],
    remote: &[f32],
    local_start: usize,
    local_end: usize,
    max_delay_frames: usize,
) -> Option<AudioFit> {
    let local_end = local_end.min(local.len());
    if local_start >= local_end || local_end - local_start < MIN_ALIGNED_FRAMES {
        return None;
    }
    let min_energy = (10.0_f32.powf(SILENCE_DBFS / 20.0)).powi(2);
    let mut best: Option<(AudioFit, f64)> = None;
    for delay_frames in 0..=max_delay_frames {
        if delay_frames > local_start {
            break;
        }
        let remote_start = local_start - delay_frames;
        let available = remote.len().saturating_sub(remote_start);
        let length = (local_end - local_start).min(available);
        if length < MIN_ALIGNED_FRAMES {
            continue;
        }
        let local_slice = &local[local_start..local_start + length];
        let remote_slice = &remote[remote_start..remote_start + length];
        let local_energy: f64 = local_slice.iter().map(|v| f64::from(*v).powi(2)).sum();
        let remote_energy: f64 = remote_slice.iter().map(|v| f64::from(*v).powi(2)).sum();
        let count = f64::from(u32::try_from(length).unwrap_or(u32::MAX));
        if local_energy / count <= f64::from(min_energy)
            || remote_energy / count <= f64::from(min_energy)
        {
            continue;
        }
        let dot: f64 = local_slice
            .iter()
            .zip(remote_slice)
            .map(|(left, right)| f64::from(*left) * f64::from(*right))
            .sum();
        if dot <= 0.0 {
            continue;
        }
        let residual_ratio = (1.0 - (dot * dot) / (remote_energy * local_energy)).max(0.0);
        let level_db = 10.0 * (local_energy / remote_energy).log10();
        let envelope_correlation = centered_log_correlation(local_slice, remote_slice);
        let score = residual_ratio + (1.0 - envelope_correlation);
        #[allow(clippy::cast_possible_truncation)]
        let delay_ms = (delay_frames * FRAME_MS) as i64;
        #[allow(clippy::cast_possible_truncation)]
        let fit = AudioFit {
            delay_ms,
            level_db: level_db as f32,
            residual_ratio: residual_ratio as f32,
            envelope_correlation: envelope_correlation as f32,
        };
        let replace = best
            .as_ref()
            .is_none_or(|(_, best_score)| score < *best_score - 1e-9);
        if replace {
            best = Some((fit, score));
        }
    }
    best.map(|(fit, _)| fit)
}

fn centered_log_correlation(local: &[f32], remote: &[f32]) -> f64 {
    let local_logs: Vec<f64> = local
        .iter()
        .map(|value| (f64::from(*value) + ENVELOPE_FLOOR).ln())
        .collect();
    let remote_logs: Vec<f64> = remote
        .iter()
        .map(|value| (f64::from(*value) + ENVELOPE_FLOOR).ln())
        .collect();
    let count = f64::from(u32::try_from(local_logs.len()).unwrap_or(u32::MAX));
    let local_mean = local_logs.iter().sum::<f64>() / count;
    let remote_mean = remote_logs.iter().sum::<f64>() / count;
    let mut covariance = 0.0;
    let mut local_variance = 0.0;
    let mut remote_variance = 0.0;
    for (local_value, remote_value) in local_logs.iter().zip(&remote_logs) {
        let local_delta = local_value - local_mean;
        let remote_delta = remote_value - remote_mean;
        covariance += local_delta * remote_delta;
        local_variance += local_delta * local_delta;
        remote_variance += remote_delta * remote_delta;
    }
    if local_variance <= 1e-4 || remote_variance <= 1e-4 {
        return 0.0;
    }
    (covariance / (local_variance * remote_variance).sqrt()).clamp(-1.0, 1.0)
}

fn tokens(text: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut current = String::new();
    for character in text.to_lowercase().chars() {
        if character.is_alphanumeric() {
            current.push(character);
        } else if !current.is_empty() {
            result.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        result.push(current);
    }
    result
}

fn similarity(left: &[String], right: &[String]) -> f32 {
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    let mut previous = vec![0_usize; right.len() + 1];
    let mut current = vec![0_usize; right.len() + 1];
    for left_token in left {
        for (index, right_token) in right.iter().enumerate() {
            current[index + 1] = if left_token == right_token {
                previous[index] + 1
            } else {
                current[index].max(previous[index + 1])
            };
        }
        std::mem::swap(&mut previous, &mut current);
        current.fill(0);
    }
    let lcs = previous[right.len()];
    #[allow(clippy::cast_precision_loss)]
    let score = (2 * lcs) as f32 / (left.len() + right.len()) as f32;
    score
}

fn remote_text_similarity(
    text: &str,
    start_ms: u64,
    end_ms: u64,
    remote: &Transcript,
    delay_ms: i64,
    window_ms: u64,
) -> f32 {
    let local_tokens = tokens(text);
    if local_tokens.is_empty() {
        return 0.0;
    }
    let local_start = i64::try_from(start_ms).unwrap_or(i64::MAX);
    let local_end = i64::try_from(end_ms).unwrap_or(i64::MAX);
    let window = i64::try_from(window_ms).unwrap_or(i64::MAX);
    let mut overlapping = Vec::new();
    let mut best: f32 = 0.0;
    for utterance in &remote.utterances {
        let remote_start = i64::try_from(utterance.start_ms)
            .unwrap_or(i64::MAX)
            .saturating_sub(delay_ms);
        let remote_end = i64::try_from(utterance.end_ms)
            .unwrap_or(i64::MAX)
            .saturating_sub(delay_ms);
        if remote_end + window < local_start || remote_start - window > local_end {
            continue;
        }
        let candidate = tokens(&utterance.text);
        if candidate.is_empty() {
            continue;
        }
        best = best.max(similarity(&local_tokens, &candidate));
        overlapping.push((utterance.start_ms, candidate));
    }
    overlapping.sort_by_key(|(start, _)| *start);
    let combined: Vec<String> = overlapping
        .into_iter()
        .flat_map(|(_, tokens)| tokens)
        .collect();
    best.max(similarity(&local_tokens, &combined))
}

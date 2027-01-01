//! Candle Whisper inference for the in-process ASR tier.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use candle_core::{Device, IndexOp, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::whisper::{
    Config as WhisperConfig, DTYPE, HOP_LENGTH, LOGPROB_THRESHOLD, N_FRAMES, NO_SPEECH_THRESHOLD,
    SAMPLE_RATE, audio, model::Whisper,
};
use sap_domain::{LanguageEvidence, Transcript, TranscriptStatus, Utterance, Word};
use sap_processing::{apply_language_review_flag, expected_languages_support};
use tokenizers::Tokenizer;

const MEL_FILTERS_80: &[u8] = include_bytes!("../assets/melfilters.bytes");
const MEL_FILTERS_128: &[u8] = include_bytes!("../assets/melfilters128.bytes");

/// Whisper's supported language codes and the token suffix for each.
const LANGUAGES: [(&str, &str); 99] = [
    ("en", "en"),
    ("zh", "zh"),
    ("de", "de"),
    ("es", "es"),
    ("ru", "ru"),
    ("ko", "ko"),
    ("fr", "fr"),
    ("ja", "ja"),
    ("pt", "pt"),
    ("tr", "tr"),
    ("pl", "pl"),
    ("ca", "ca"),
    ("nl", "nl"),
    ("ar", "ar"),
    ("sv", "sv"),
    ("it", "it"),
    ("id", "id"),
    ("hi", "hi"),
    ("fi", "fi"),
    ("vi", "vi"),
    ("he", "he"),
    ("uk", "uk"),
    ("el", "el"),
    ("ms", "ms"),
    ("cs", "cs"),
    ("ro", "ro"),
    ("da", "da"),
    ("hu", "hu"),
    ("ta", "ta"),
    ("no", "no"),
    ("th", "th"),
    ("ur", "ur"),
    ("hr", "hr"),
    ("bg", "bg"),
    ("lt", "lt"),
    ("la", "la"),
    ("mi", "mi"),
    ("ml", "ml"),
    ("cy", "cy"),
    ("sk", "sk"),
    ("te", "te"),
    ("fa", "fa"),
    ("lv", "lv"),
    ("bn", "bn"),
    ("sr", "sr"),
    ("az", "az"),
    ("sl", "sl"),
    ("kn", "kn"),
    ("et", "et"),
    ("mk", "mk"),
    ("br", "br"),
    ("eu", "eu"),
    ("is", "is"),
    ("hy", "hy"),
    ("ne", "ne"),
    ("mn", "mn"),
    ("bs", "bs"),
    ("kk", "kk"),
    ("sq", "sq"),
    ("sw", "sw"),
    ("gl", "gl"),
    ("mr", "mr"),
    ("pa", "pa"),
    ("si", "si"),
    ("km", "km"),
    ("sn", "sn"),
    ("yo", "yo"),
    ("so", "so"),
    ("af", "af"),
    ("oc", "oc"),
    ("ka", "ka"),
    ("be", "be"),
    ("tg", "tg"),
    ("sd", "sd"),
    ("gu", "gu"),
    ("am", "am"),
    ("yi", "yi"),
    ("lo", "lo"),
    ("uz", "uz"),
    ("fo", "fo"),
    ("ht", "ht"),
    ("ps", "ps"),
    ("tk", "tk"),
    ("nn", "nn"),
    ("mt", "mt"),
    ("sa", "sa"),
    ("lb", "lb"),
    ("my", "my"),
    ("bo", "bo"),
    ("tl", "tl"),
    ("mg", "mg"),
    ("as", "as"),
    ("tt", "tt"),
    ("haw", "haw"),
    ("ln", "ln"),
    ("ha", "ha"),
    ("ba", "ba"),
    ("jw", "jw"),
    ("su", "su"),
];

/// One decoded 30-second segment.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct WhisperSegment {
    pub(crate) start_ms: u64,
    pub(crate) end_ms: u64,
    pub(crate) text: String,
    pub(crate) avg_logprob: f32,
}

/// Decoded Whisper output before conversion to the domain transcript.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct WhisperOutput {
    pub(crate) language: Option<String>,
    pub(crate) language_evidence: Option<LanguageEvidence>,
    pub(crate) segments: Vec<WhisperSegment>,
    pub(crate) warnings: Vec<String>,
}

impl WhisperOutput {
    pub(crate) fn into_transcript(self) -> Transcript {
        let language = self.language;
        let utterances = self
            .segments
            .into_iter()
            .filter(|segment| !segment.text.trim().is_empty())
            .map(|segment| utterance_from_segment(&segment, language.as_deref()))
            .collect();
        let mut transcript = Transcript {
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            language_evidence: self.language_evidence,
            status: TranscriptStatus::Final,
            language: language.clone(),
            utterances,
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: self.warnings,
            languages: Vec::new(),
        };
        apply_language_review_flag(&mut transcript);
        transcript.update_language_summary();
        transcript
    }
}

fn utterance_from_segment(segment: &WhisperSegment, language: Option<&str>) -> Utterance {
    let tokens: Vec<&str> = segment.text.split_whitespace().collect();
    let duration = segment.end_ms.saturating_sub(segment.start_ms);
    let step = if tokens.is_empty() {
        0
    } else {
        duration / tokens.len() as u64
    };
    let confidence = segment.avg_logprob.exp().clamp(0.0, 1.0);
    let words = tokens
        .iter()
        .enumerate()
        .map(|(index, token)| Word {
            id: uuid::Uuid::new_v4(),
            start_ms: segment.start_ms + index as u64 * step,
            end_ms: segment.start_ms + (index as u64 + 1) * step,
            text: if index == 0 {
                (*token).to_owned()
            } else {
                format!(" {token}")
            },
            confidence: Some(confidence),
            estimated: true,
        })
        .collect();
    Utterance {
        id: uuid::Uuid::new_v4(),
        start_ms: segment.start_ms,
        end_ms: segment.end_ms,
        text: tokens.join(" "),
        speaker: None,
        words,
        agreement_score: None,
        confidence_score: None,
        flag_reasons: Vec::new(),
        flagged_for_review: false,
        contested_spans: Vec::new(),
        keyterms: Vec::new(),
        echo: None,
        language: language.map(str::to_owned),
        language_confidence: language.map(|_| 1.0),
        language_source: language.map(|_| sap_domain::LanguageSource::Detected),
    }
}

struct DecodedSegment {
    text: String,
    avg_logprob: f64,
    no_speech_prob: f64,
}

/// Chosen language and any expected-languages evidence for one decode.
#[derive(Debug, Clone, PartialEq)]
struct LanguageChoice {
    code: Option<String>,
    token: Option<u32>,
    allowed_mass: Option<f32>,
    fell_back: bool,
    warning: Option<String>,
}

fn whisper_language_matches(allowed: &str, model_code: &str) -> bool {
    sap_processing::normalize_language_code(model_code).is_some_and(|code| code == allowed)
}

/// Selects auto/restricted language from raw language-token logits.
fn select_language_from_logits(
    candidates: &[(u32, &'static str)],
    logits: &[f32],
    expected_languages: Option<&[String]>,
) -> Option<LanguageChoice> {
    let scored: Vec<(u32, &'static str, f32)> = candidates
        .iter()
        .filter_map(|(id, code)| {
            logits
                .get(*id as usize)
                .filter(|value| value.is_finite())
                .map(|value| (*id, *code, *value))
        })
        .collect();
    let expected = expected_languages.map(sap_processing::canonical_language_list);
    if let Some(expected) = expected.as_deref().filter(|list| !list.is_empty()) {
        let allowed: Vec<(u32, &'static str, f32)> = scored
            .iter()
            .filter(|(_, code, _)| {
                expected
                    .iter()
                    .any(|allowed| whisper_language_matches(allowed, code))
            })
            .copied()
            .collect();
        if !allowed.is_empty() {
            let (best_id, best_code, _) = *allowed
                .iter()
                .max_by(|left, right| left.2.total_cmp(&right.2))?;
            let max_logit = scored.iter().map(|(_, _, value)| *value).reduce(f32::max)?;
            let total: f32 = scored
                .iter()
                .map(|(_, _, value)| (value - max_logit).exp())
                .sum();
            let in_list: f32 = allowed
                .iter()
                .map(|(_, _, value)| (value - max_logit).exp())
                .sum();
            let allowed_mass = if total > 0.0 {
                (in_list / total).clamp(0.0, 1.0)
            } else {
                0.0
            };
            return Some(LanguageChoice {
                code: Some(best_code.to_owned()),
                token: Some(best_id),
                allowed_mass: Some(allowed_mass),
                fell_back: false,
                warning: None,
            });
        }
    }
    let (best_id, best_code, _) = *scored
        .iter()
        .max_by(|left, right| left.2.total_cmp(&right.2))?;
    Some(LanguageChoice {
        code: Some(best_code.to_owned()),
        token: Some(best_id),
        allowed_mass: None,
        fell_back: false,
        warning: None,
    })
}

fn whisper_language_evidence(
    allowed_mass: Option<f32>,
    fell_back: bool,
) -> Option<LanguageEvidence> {
    let allowed_mass = allowed_mass?;
    let threshold = expected_languages_support(Some("whisper")).review_threshold;
    Some(LanguageEvidence {
        allowed_mass: Some(allowed_mass),
        fallback_used: fell_back,
        low_score: fell_back || allowed_mass < threshold,
    })
}

/// Loaded Whisper model, tokenizer, and mel filterbank.
pub(crate) struct WhisperRuntime {
    model: Whisper,
    tokenizer: Tokenizer,
    device: Device,
    mel_filters: Vec<f32>,
}

impl WhisperRuntime {
    pub(crate) fn load(asset_dir: &Path) -> Result<Self, String> {
        let config_path = asset_dir.join("config.json");
        let tokenizer_path = asset_dir.join("tokenizer.json");
        let weights_path = asset_dir.join("model.safetensors");
        for path in [&config_path, &tokenizer_path, &weights_path] {
            if !path.is_file() {
                return Err(format!(
                    "whisper model asset {} is missing; package config.json, tokenizer.json, and model.safetensors",
                    path.display()
                ));
            }
        }
        let config_json = std::fs::read_to_string(&config_path)
            .map_err(|error| format!("cannot read whisper config: {error}"))?;
        let config: WhisperConfig = serde_json::from_str(&config_json)
            .map_err(|error| format!("invalid whisper config: {error}"))?;
        let mel_filters = mel_filters(config.num_mel_bins)?;
        let tokenizer = tokenizers::Tokenizer::from_file(&tokenizer_path)
            .map_err(|error| format!("cannot load whisper tokenizer: {error}"))?;
        let device = select_device()?;
        let weights = std::fs::read(&weights_path)
            .map_err(|error| format!("cannot read whisper weights: {error}"))?;
        let vb = VarBuilder::from_buffered_safetensors(weights, DTYPE, &device)
            .map_err(|error| format!("cannot parse whisper safetensors weights: {error}"))?;
        let model = Whisper::load(&vb, config)
            .map_err(|error| format!("cannot build whisper model: {error}"))?;
        tracing::info!(
            device = ?device,
            mel_bins = model.config.num_mel_bins,
            "loaded in-process Candle Whisper model"
        );
        Ok(Self {
            model,
            tokenizer,
            device,
            mel_filters,
        })
    }

    pub(crate) fn transcribe_pcm(
        &mut self,
        samples: &[f32],
        language: Option<&str>,
        expected_languages: Option<&[String]>,
    ) -> Result<WhisperOutput, String> {
        let sample_rate = u32::try_from(SAMPLE_RATE).unwrap_or(16_000);
        let trimmed = sap_audio::io::trim_near_silent_edges_with_offset(
            samples,
            sample_rate,
            sap_audio::io::EDGE_KEEP_MS,
        );
        if trimmed.is_empty() {
            return Ok(WhisperOutput {
                language: language.map(str::to_owned),
                language_evidence: None,
                segments: Vec::new(),
                warnings: Vec::new(),
            });
        }
        let offset_ms = trimmed.start_ms();
        let original_ms = trimmed.original_duration_ms();
        let samples = trimmed.samples.as_slice();
        let duration_ms = u64::try_from(samples.len() * 1000 / SAMPLE_RATE).unwrap_or(0);
        let mel = audio::pcm_to_mel(&self.model.config, samples, &self.mel_filters);
        let bins = self.model.config.num_mel_bins;
        if !mel.len().is_multiple_of(bins) {
            return Err("mel spectrogram length is not divisible by mel bins".into());
        }
        let frames = mel.len() / bins;
        let mel = Tensor::from_vec(mel, (1, bins, frames), &self.device)
            .map_err(|error| format!("cannot build mel tensor: {error}"))?;
        let choice = self.resolve_language(&mel, language, expected_languages)?;
        let language_code = choice.code.clone();
        let language_token = choice.token;
        let language_evidence = whisper_language_evidence(choice.allowed_mass, choice.fell_back);
        let warnings = choice.warning.into_iter().collect();
        let mut segments = Vec::new();
        let total_frames = mel
            .dims3()
            .map_err(|error| format!("invalid mel shape: {error}"))?
            .2;
        for (seek, segment_size, relative_start, relative_end) in
            mel_windows(total_frames, duration_ms)
        {
            let (start_ms, end_ms) =
                shift_whisper_range(relative_start, relative_end, offset_ms, original_ms);
            let mel_segment = mel
                .narrow(2, seek, segment_size)
                .map_err(|error| format!("cannot slice mel segment: {error}"))?;
            let mel_segment = if segment_size < N_FRAMES {
                mel_segment
                    .pad_with_zeros(2, 0, N_FRAMES - segment_size)
                    .map_err(|error| format!("cannot pad mel segment: {error}"))?
            } else {
                mel_segment
            };
            let decoded = self.decode_segment(&mel_segment, language_token)?;
            if decoded.no_speech_prob > NO_SPEECH_THRESHOLD
                && decoded.avg_logprob < LOGPROB_THRESHOLD
            {
                tracing::debug!(start_ms, end_ms, "whisper segment skipped as silence");
                continue;
            }
            let text = decoded.text.trim().to_owned();
            if text.is_empty() {
                continue;
            }
            segments.push(WhisperSegment {
                start_ms,
                end_ms,
                text,
                avg_logprob: decoded.avg_logprob as f32,
            });
        }
        Ok(WhisperOutput {
            language: language_code,
            language_evidence,
            segments,
            warnings,
        })
    }

    fn resolve_language(
        &mut self,
        mel: &Tensor,
        requested: Option<&str>,
        expected_languages: Option<&[String]>,
    ) -> Result<LanguageChoice, String> {
        if let Some(code) = requested {
            let normalized = code.trim().to_ascii_lowercase();
            let primary = normalized.split('-').next().unwrap_or_default();
            let token = format!("<|{primary}|>");
            let Some(id) = self.tokenizer.token_to_id(&token) else {
                return Err(format!(
                    "whisper model does not support requested language '{code}'"
                ));
            };
            return Ok(LanguageChoice {
                code: Some(primary.to_owned()),
                token: Some(id),
                allowed_mass: None,
                fell_back: false,
                warning: None,
            });
        }
        let candidates: Vec<(u32, &'static str)> = LANGUAGES
            .iter()
            .filter_map(|(code, _)| {
                self.tokenizer
                    .token_to_id(&format!("<|{code}|>"))
                    .map(|id| (id, *code))
            })
            .collect();
        if candidates.is_empty() {
            // English-only Whisper checkpoints have no language tokens.
            if let Some(expected) = expected_languages {
                let expected = sap_processing::canonical_language_list(expected);
                if expected.iter().any(|code| code == "en") {
                    return Ok(LanguageChoice {
                        code: Some("en".into()),
                        token: None,
                        allowed_mass: Some(1.0),
                        fell_back: false,
                        warning: None,
                    });
                }
                if !expected.is_empty() {
                    return Ok(LanguageChoice {
                        code: Some("en".into()),
                        token: None,
                        allowed_mass: None,
                        fell_back: false,
                        warning: Some(
                            "candle whisper is English-only and does not support expected_languages; expected_languages ignored"
                                .into(),
                        ),
                    });
                }
            }
            return Ok(LanguageChoice {
                code: Some("en".into()),
                token: None,
                allowed_mass: None,
                fell_back: false,
                warning: None,
            });
        }
        let sot = token_id(
            &self.tokenizer,
            candle_transformers::models::whisper::SOT_TOKEN,
        )?;
        let mel = mel
            .narrow(
                2,
                0,
                mel.dims3()
                    .map_err(|error| error.to_string())?
                    .2
                    .min(N_FRAMES),
            )
            .map_err(|error| error.to_string())?;
        let audio_features = self
            .model
            .encoder
            .forward(&mel, true)
            .map_err(|error| format!("whisper encoder failed: {error}"))?;
        let tokens = Tensor::new(&[[sot]], &self.device)
            .map_err(|error| format!("cannot build whisper prompt: {error}"))?;
        let ys = self
            .model
            .decoder
            .forward(&tokens, &audio_features, true)
            .map_err(|error| format!("whisper decoder failed: {error}"))?;
        let logits = self
            .model
            .decoder
            .final_linear(&ys.i(..1).map_err(|error| error.to_string())?)
            .and_then(|tensor| tensor.i(0))
            .and_then(|tensor| tensor.i(0))
            .and_then(|tensor| tensor.to_vec1::<f32>())
            .map_err(|error| format!("whisper language logits failed: {error}"))?;
        select_language_from_logits(&candidates, &logits, expected_languages).ok_or_else(|| {
            "whisper tokenizer language tokens are outside the model vocabulary".to_owned()
        })
    }

    fn decode_segment(
        &mut self,
        mel: &Tensor,
        language_token: Option<u32>,
    ) -> Result<DecodedSegment, String> {
        self.model.reset_kv_cache();
        let audio_features = self
            .model
            .encoder
            .forward(mel, true)
            .map_err(|error| format!("whisper encoder failed: {error}"))?;
        let sot = token_id(
            &self.tokenizer,
            candle_transformers::models::whisper::SOT_TOKEN,
        )?;
        let transcribe = token_id(
            &self.tokenizer,
            candle_transformers::models::whisper::TRANSCRIBE_TOKEN,
        )
        .ok();
        let no_timestamps = token_id(
            &self.tokenizer,
            candle_transformers::models::whisper::NO_TIMESTAMPS_TOKEN,
        )
        .ok();
        let eot = token_id(
            &self.tokenizer,
            candle_transformers::models::whisper::EOT_TOKEN,
        )?;
        let no_speech = candle_transformers::models::whisper::NO_SPEECH_TOKENS
            .iter()
            .find_map(|token| token_id(&self.tokenizer, token).ok());
        let mut tokens = vec![sot];
        if let Some(language) = language_token {
            tokens.push(language);
        }
        if let Some(transcribe) = transcribe {
            tokens.push(transcribe);
        }
        if let Some(no_timestamps) = no_timestamps {
            tokens.push(no_timestamps);
        }
        let max_tokens = (self.model.config.max_target_positions / 2).max(1);
        let mut sum_logprob = 0_f64;
        let mut generated = 0_usize;
        let mut no_speech_prob = 0_f64;
        for step in 0..max_tokens {
            let input = Tensor::new(tokens.as_slice(), &self.device)
                .map_err(|error| format!("cannot build whisper tokens: {error}"))?
                .unsqueeze(0)
                .map_err(|error| format!("cannot batch whisper tokens: {error}"))?;
            let ys = self
                .model
                .decoder
                .forward(&input, &audio_features, step == 0)
                .map_err(|error| format!("whisper decoder failed: {error}"))?;
            let seq_len = ys
                .dims3()
                .map_err(|error| format!("invalid whisper decoder shape: {error}"))?
                .1;
            let logits = self
                .model
                .decoder
                .final_linear(
                    &ys.i((..1, seq_len.saturating_sub(1)..))
                        .map_err(|error| error.to_string())?,
                )
                .and_then(|tensor| tensor.i(0))
                .and_then(|tensor| tensor.i(0))
                .and_then(|tensor| tensor.to_vec1::<f32>())
                .map_err(|error| format!("whisper logits failed: {error}"))?;
            let mut logits = logits;
            for &suppressed in &self.model.config.suppress_tokens {
                if let Some(value) = logits.get_mut(suppressed as usize) {
                    *value = f32::NEG_INFINITY;
                }
            }
            if step == 0 {
                no_speech_prob =
                    no_speech.map_or(0.0, |id| softmax_probability(&logits, id as usize) as f64);
            }
            let (index, max) = logits
                .iter()
                .enumerate()
                .filter(|(_, value)| value.is_finite())
                .max_by(|(_, left), (_, right)| left.total_cmp(right))
                .map(|(index, value)| (index, *value))
                .ok_or_else(|| "whisper produced no finite logits".to_owned())?;
            let log_denom = max
                + logits
                    .iter()
                    .filter(|value| value.is_finite())
                    .map(|value| (*value - max).exp())
                    .sum::<f32>()
                    .ln();
            let next = index as u32;
            tokens.push(next);
            generated += 1;
            sum_logprob += f64::from(max - log_denom);
            if next == eot {
                break;
            }
        }
        let text = self
            .tokenizer
            .decode(&tokens, true)
            .map_err(|error| format!("cannot decode whisper tokens: {error}"))?;
        let avg_logprob = if generated == 0 {
            0.0
        } else {
            sum_logprob / generated as f64
        };
        Ok(DecodedSegment {
            text,
            avg_logprob,
            no_speech_prob,
        })
    }
}

const FRAMES_PER_SECOND: usize = SAMPLE_RATE / HOP_LENGTH;

fn frames_to_ms(frames: usize) -> u64 {
    frames as u64 * 1000 / FRAMES_PER_SECOND as u64
}

fn shift_whisper_range(start_ms: u64, end_ms: u64, offset_ms: u64, original_ms: u64) -> (u64, u64) {
    let start_ms = start_ms.saturating_add(offset_ms).min(original_ms);
    let end_ms = end_ms
        .saturating_add(offset_ms)
        .min(original_ms)
        .max(start_ms);
    (start_ms, end_ms)
}

fn mel_windows(total_frames: usize, duration_ms: u64) -> Vec<(usize, usize, u64, u64)> {
    let mut windows = Vec::new();
    let mut seek = 0_usize;
    while seek < total_frames {
        let start_ms = frames_to_ms(seek);
        if start_ms >= duration_ms {
            break;
        }
        let segment_size = (total_frames - seek).min(N_FRAMES);
        let end_ms = (start_ms + frames_to_ms(segment_size)).min(duration_ms);
        windows.push((seek, segment_size, start_ms, end_ms));
        seek += segment_size;
    }
    windows
}

fn token_id(tokenizer: &Tokenizer, token: &str) -> Result<u32, String> {
    tokenizer
        .token_to_id(token)
        .ok_or_else(|| format!("whisper tokenizer is missing {token}"))
}

fn softmax_probability(logits: &[f32], index: usize) -> f32 {
    let Some(max) = logits
        .iter()
        .copied()
        .filter(|value| value.is_finite())
        .reduce(f32::max)
    else {
        return 0.0;
    };
    let denominator: f32 = logits
        .iter()
        .filter(|value| value.is_finite())
        .map(|value| (*value - max).exp())
        .sum();
    if denominator <= 0.0 {
        return 0.0;
    }
    logits
        .get(index)
        .filter(|value| value.is_finite())
        .map_or(0.0, |value| (*value - max).exp() / denominator)
}

fn mel_filters(bins: usize) -> Result<Vec<f32>, String> {
    let bytes = match bins {
        80 => MEL_FILTERS_80,
        128 => MEL_FILTERS_128,
        other => return Err(format!("unsupported whisper mel bin count {other}")),
    };
    if !bytes.len().is_multiple_of(4) {
        return Err("embedded mel filter table is malformed".into());
    }
    Ok(bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| f32::from_le_bytes(*chunk))
        .collect())
}

fn select_device() -> Result<Device, String> {
    let preference = std::env::var("SAP_CANDLE_DEVICE")
        .ok()
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty());
    match preference.as_deref() {
        None | Some("auto") => {
            #[cfg(feature = "cuda")]
            if let Ok(device) = Device::new_cuda(0) {
                return Ok(device);
            }
            #[cfg(feature = "metal")]
            if let Ok(device) = Device::new_metal(0) {
                return Ok(device);
            }
            Ok(Device::Cpu)
        }
        Some("cpu") => Ok(Device::Cpu),
        Some(value) if value.starts_with("cuda") => {
            let ordinal = device_ordinal(value).unwrap_or(0);
            Device::new_cuda(ordinal)
                .map_err(|error| format!("cannot select CUDA device '{value}': {error}"))
        }
        Some(value) if value.starts_with("metal") => {
            let ordinal = device_ordinal(value).unwrap_or(0);
            Device::new_metal(ordinal)
                .map_err(|error| format!("cannot select Metal device '{value}': {error}"))
        }
        Some(other) => Err(format!(
            "unknown SAP_CANDLE_DEVICE '{other}'; use auto, cpu, cuda:<n>, or metal:<n>"
        )),
    }
}

fn device_ordinal(value: &str) -> Option<usize> {
    value
        .split_once(':')
        .and_then(|(_, ordinal)| ordinal.parse().ok())
}

/// Thread-safe owner of the mutable Candle Whisper state.
pub(crate) struct WhisperEngine {
    asset_dir: PathBuf,
    runtime: Mutex<WhisperRuntime>,
}

impl WhisperEngine {
    pub(crate) fn load(asset_dir: &Path) -> Result<Self, String> {
        let runtime = WhisperRuntime::load(asset_dir)?;
        Ok(Self {
            asset_dir: asset_dir.to_path_buf(),
            runtime: Mutex::new(runtime),
        })
    }

    pub(crate) fn transcribe_pcm(
        &self,
        samples: &[f32],
        language: Option<&str>,
        expected_languages: Option<&[String]>,
    ) -> Result<WhisperOutput, String> {
        let mut runtime = match self.runtime.lock() {
            Ok(runtime) => runtime,
            Err(poisoned) => {
                let mut runtime = poisoned.into_inner();
                *runtime = WhisperRuntime::load(&self.asset_dir).map_err(|error| {
                    format!("whisper model state was poisoned and reload failed: {error}")
                })?;
                self.runtime.clear_poison();
                runtime
            }
        };
        runtime.transcribe_pcm(samples, language, expected_languages)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_mel_filterbanks_match_whisper_shape() {
        assert_eq!(mel_filters(80).unwrap().len(), 80 * 201);
        assert_eq!(mel_filters(128).unwrap().len(), 128 * 201);
        assert!(mel_filters(64).is_err());
    }

    #[test]
    fn restricted_language_pick_reports_allowed_mass_and_falls_back_to_plain_auto_when_unknown() {
        let candidates = [(1_u32, "en"), (2, "es"), (3, "fr")];
        let logits = vec![0.0_f32, 2.0, 1.0, 0.0];
        let expected = vec!["iw".to_owned(), "EN-us".to_owned(), "es_MX".to_owned()];
        let choice = select_language_from_logits(&candidates, &logits, Some(&expected)).unwrap();
        assert_eq!(choice.code.as_deref(), Some("en"));
        assert_eq!(choice.token, Some(1));
        let mass = choice.allowed_mass.expect("restricted pick reports mass");
        let total = 2.0_f32.exp() + 1.0_f32.exp() + 1.0;
        let expected_mass = (2.0_f32.exp() + 1.0_f32.exp()) / total;
        assert!(
            (mass - expected_mass).abs() < 1e-6,
            "{mass} vs {expected_mass}"
        );
        assert!(!choice.fell_back);
        assert_eq!(choice.warning, None);

        let unrestricted = select_language_from_logits(&candidates, &logits, None).unwrap();
        assert_eq!(unrestricted.code.as_deref(), Some("en"));
        assert_eq!(unrestricted.allowed_mass, None);

        let unsupported = vec!["zh".to_owned()];
        let plain = select_language_from_logits(&candidates, &logits, Some(&unsupported)).unwrap();
        assert_eq!(plain.code.as_deref(), Some("en"));
        assert_eq!(plain.allowed_mass, None);
    }

    #[test]
    fn restricted_language_evidence_sets_low_score_and_flags_review() {
        let high = whisper_language_evidence(Some(0.95), false).unwrap();
        assert!(!high.low_score);
        let low = whisper_language_evidence(Some(0.4), false).unwrap();
        assert!(low.low_score);
        assert_eq!(low.allowed_mass, Some(0.4));
        let fell_back = whisper_language_evidence(Some(0.95), true).unwrap();
        assert!(fell_back.low_score);
        assert!(fell_back.fallback_used);

        let output = WhisperOutput {
            language: Some("en".into()),
            language_evidence: Some(low),
            segments: vec![WhisperSegment {
                start_ms: 0,
                end_ms: 1_000,
                text: " hello".into(),
                avg_logprob: -0.2,
            }],
            warnings: Vec::new(),
        };
        let transcript = output.into_transcript();
        assert!(transcript.utterances[0].flagged_for_review);
        assert_eq!(
            transcript
                .language_evidence
                .and_then(|evidence| evidence.allowed_mass),
            Some(0.4)
        );
    }

    #[test]
    fn converts_segments_to_timed_words_without_weights() {
        let output = WhisperOutput {
            language: Some("en".into()),
            language_evidence: None,
            segments: vec![
                WhisperSegment {
                    start_ms: 1_000,
                    end_ms: 2_000,
                    text: " hello world".into(),
                    avg_logprob: -0.25,
                },
                WhisperSegment {
                    start_ms: 2_000,
                    end_ms: 3_000,
                    text: "   ".into(),
                    avg_logprob: -1.0,
                },
            ],
            warnings: Vec::new(),
        };
        let transcript = output.into_transcript();
        assert_eq!(transcript.status, TranscriptStatus::Final);
        assert_eq!(transcript.language.as_deref(), Some("en"));
        assert_eq!(transcript.utterances.len(), 1);
        assert_eq!(transcript.languages, vec!["en".to_owned()]);
        let utterance = &transcript.utterances[0];
        assert_eq!(utterance.language.as_deref(), Some("en"));
        assert_eq!(
            utterance.language_source,
            Some(sap_domain::LanguageSource::Detected)
        );
        assert_eq!(utterance.language_confidence, Some(1.0));
        assert_eq!(utterance.text, "hello world");
        assert_eq!(utterance.start_ms, 1_000);
        assert_eq!(utterance.end_ms, 2_000);
        assert_eq!(utterance.words.len(), 2);
        assert_eq!(utterance.words[0].start_ms, 1_000);
        assert_eq!(utterance.words[1].end_ms, 2_000);
        assert!((utterance.words[0].confidence.unwrap() - (-0.25_f32).exp()).abs() < 1e-5);
    }

    #[test]
    fn converts_mel_frames_to_milliseconds() {
        assert_eq!(frames_to_ms(0), 0);
        assert_eq!(frames_to_ms(100), 1_000);
        assert_eq!(frames_to_ms(3_000), 30_000);
    }

    #[test]
    fn splits_mel_into_30_second_windows_and_clips_to_audio_duration() {
        assert_eq!(mel_windows(3_000, 30_000), vec![(0, 3_000, 0, 30_000)]);
        assert_eq!(
            mel_windows(4_500, 40_000),
            vec![(0, 3_000, 0, 30_000), (3_000, 1_500, 30_000, 40_000),]
        );
        assert_eq!(
            mel_windows(4_500, 30_006),
            vec![(0, 3_000, 0, 30_000), (3_000, 1_500, 30_000, 30_006),]
        );
        assert_eq!(
            mel_windows(6_000, 45_000),
            vec![(0, 3_000, 0, 30_000), (3_000, 3_000, 30_000, 45_000),]
        );
    }

    #[test]
    fn softmax_probability_is_stable() {
        let probabilities: [f32; 3] = [0.25, 0.25, 0.5];
        let logits: Vec<f32> = probabilities.iter().map(|value| f32::ln(*value)).collect();
        assert!((softmax_probability(&logits, 2) - 0.5).abs() < 1e-5);
        assert_eq!(softmax_probability(&[f32::NEG_INFINITY], 0), 0.0);
    }

    #[test]
    fn loads_missing_whisper_assets_with_clear_error() {
        let directory = tempfile::tempdir().unwrap();
        let error = WhisperEngine::load(directory.path()).err().unwrap();
        assert!(error.contains("config.json"), "{error}");
        assert!(error.contains("model.safetensors"), "{error}");
    }
    #[test]
    fn trim_offset_shifts_segment_and_word_times_after_leading_silence() {
        let mut samples = vec![0.0_f32; 16_000 * 2];
        samples.extend(sap_audio::io::generate_sine_wave(440.0, 16_000, 0.5));
        let trimmed = sap_audio::io::trim_near_silent_edges_with_offset(&samples, 16_000, 500);
        assert!(trimmed.start_ms() > 500, "{}", trimmed.start_ms());
        assert_eq!(trimmed.original_duration_ms(), 2_500);
        let (start_ms, end_ms) =
            shift_whisper_range(0, 500, trimmed.start_ms(), trimmed.original_duration_ms());
        assert!(start_ms > 500);
        assert_eq!(end_ms, start_ms + 500);
        assert!(end_ms <= trimmed.original_duration_ms());
        let transcript = WhisperOutput {
            language: Some("en".into()),
            language_evidence: None,
            warnings: Vec::new(),
            segments: vec![WhisperSegment {
                start_ms,
                end_ms,
                text: "hello world".into(),
                avg_logprob: -0.2,
            }],
        }
        .into_transcript();
        let utterance = &transcript.utterances[0];
        assert_eq!(utterance.start_ms, start_ms);
        assert_eq!(utterance.end_ms, end_ms);
        assert_eq!(utterance.words[0].start_ms, start_ms);
        assert_eq!(utterance.words[1].end_ms, end_ms);
    }
}

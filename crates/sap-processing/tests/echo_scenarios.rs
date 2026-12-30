use sap_domain::{Speaker, Transcript, TranscriptStatus, Utterance};
use sap_processing::{EchoConfig, mark_echo_utterances};

const SAMPLE_RATE: usize = 16_000;

fn utterance(id: u128, text: &str, start_ms: u64, end_ms: u64) -> Utterance {
    Utterance {
        id: uuid::Uuid::from_u128(id),
        start_ms,
        end_ms,
        text: text.into(),
        speaker: Some(Speaker {
            id: "local-speaker".into(),
            external_id: Some("local-user".into()),
            name: Some("Local".into()),
        }),
        words: Vec::new(),
        agreement_score: None,
        flagged_for_review: false,
        contested_spans: Vec::new(),
        keyterms: Vec::new(),
        echo: None,
        language: None,
        language_confidence: None,
        language_source: None,
        confidence_score: None,
        flag_reasons: Vec::new(),
    }
}

fn transcript(mut utterances: Vec<Utterance>) -> Transcript {
    for utterance in &mut utterances {
        utterance.echo = None;
    }
    Transcript {
        status: TranscriptStatus::Final,
        language: Some("en".into()),
        language_evidence: None,
        utterances,
        model_provenance: Vec::new(),
        skipped_speaker_ids: Vec::new(),
        warnings: Vec::new(),
        languages: Vec::new(),
        skipped_audio_ms: 0,
        speech_disagreements: Vec::new(),
        second_check_model_ms: None,
        invented_text_removed: Default::default(),
    }
}

fn samples(duration_ms: usize) -> Vec<i16> {
    vec![0; duration_ms * SAMPLE_RATE / 1000]
}

/// Writes a speech-like tone with an irregular syllable envelope into `pcm`.
fn speech(pcm: &mut [i16], start_ms: usize, end_ms: usize, amplitude: f32, seed: f32) {
    let start = start_ms * SAMPLE_RATE / 1000;
    let end = end_ms * SAMPLE_RATE / 1000;
    for (offset, sample) in pcm[start..end].iter_mut().enumerate() {
        let t = offset as f32 / SAMPLE_RATE as f32;
        let envelope = 0.35 + 0.65 * ((t * (6.0 + seed) * std::f32::consts::TAU).sin().abs());
        let carrier = (t * (170.0 + seed * 40.0) * std::f32::consts::TAU).sin();
        *sample = (amplitude * envelope * carrier * f32::from(i16::MAX)) as i16;
    }
}

/// Independent quiet speech with an irregular syllable envelope unrelated to remote.
fn independent_speech(pcm: &mut [i16], start_ms: usize, end_ms: usize, amplitude: f32) {
    let start = start_ms * SAMPLE_RATE / 1000;
    let end = end_ms * SAMPLE_RATE / 1000;
    let mut state = 0x1234_5678_u32;
    let mut envelope = 0.2_f32;
    for (offset, sample) in pcm[start..end].iter_mut().enumerate() {
        if offset % 800 == 0 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            envelope = 0.15 + ((state >> 8) % 1000) as f32 / 1000.0 * 0.85;
        }
        let t = offset as f32 / SAMPLE_RATE as f32;
        let carrier = (t * 210.0 * std::f32::consts::TAU).sin();
        *sample = (amplitude * envelope * carrier * f32::from(i16::MAX)) as i16;
    }
}

/// Creates local PCM that is a delayed, attenuated copy of remote PCM.
fn echo_of(remote: &[i16], delay_ms: usize, gain: f32) -> Vec<i16> {
    let delay = delay_ms * SAMPLE_RATE / 1000;
    let mut local = vec![0; remote.len()];
    for (index, sample) in remote.iter().enumerate() {
        if index + delay < local.len() {
            local[index + delay] = (f32::from(*sample) * gain) as i16;
        }
    }
    local
}

fn add(local: &mut [i16], other: &[i16]) {
    for (target, value) in local.iter_mut().zip(other) {
        *target = i32::from(*target)
            .saturating_add(i32::from(*value))
            .clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    }
}

fn speakers_echo() -> (Transcript, Transcript, Vec<i16>, Vec<i16>) {
    let remote = transcript(vec![utterance(1, "hello how are you today", 500, 1500)]);
    let local = transcript(vec![utterance(2, "hello how are you today", 600, 1600)]);
    let mut remote_pcm = samples(2_000);
    speech(&mut remote_pcm, 500, 1500, 0.6, 0.0);
    let local_pcm = echo_of(&remote_pcm, 100, 0.25);
    (local, remote, local_pcm, remote_pcm)
}

fn headphones_matching_words() -> (Transcript, Transcript, Vec<i16>, Vec<i16>) {
    let remote = transcript(vec![utterance(3, "see you tomorrow morning", 500, 1500)]);
    let local = transcript(vec![utterance(4, "see you tomorrow morning", 500, 1500)]);
    let mut remote_pcm = samples(2_000);
    let mut local_pcm = samples(2_000);
    speech(&mut remote_pcm, 500, 1500, 0.8, 0.0);
    speech(&mut local_pcm, 500, 1500, 0.4, 2.7);
    (local, remote, local_pcm, remote_pcm)
}

fn overlapping_speech() -> (Transcript, Transcript, Vec<i16>, Vec<i16>) {
    let remote = transcript(vec![utterance(5, "can you hear me now", 500, 1500)]);
    let local = transcript(vec![utterance(6, "yes i can hear you", 500, 1500)]);
    let mut remote_pcm = samples(2_000);
    let mut own_pcm = samples(2_000);
    speech(&mut remote_pcm, 500, 1500, 0.6, 0.0);
    speech(&mut own_pcm, 500, 1500, 0.65, 1.9);
    let mut local_pcm = echo_of(&remote_pcm, 80, 0.15);
    add(&mut local_pcm, &own_pcm);
    (local, remote, local_pcm, remote_pcm)
}

fn short_echo_reply() -> (Transcript, Transcript, Vec<i16>, Vec<i16>) {
    let remote = transcript(vec![utterance(7, "okay", 500, 800)]);
    let local = transcript(vec![utterance(8, "okay", 600, 900)]);
    let mut remote_pcm = samples(1_200);
    speech(&mut remote_pcm, 500, 800, 0.65, 0.0);
    let local_pcm = echo_of(&remote_pcm, 100, 0.3);
    (local, remote, local_pcm, remote_pcm)
}

fn short_simultaneous_reply() -> (Transcript, Transcript, Vec<i16>, Vec<i16>) {
    let remote = transcript(vec![utterance(9, "yeah", 500, 800)]);
    let local = transcript(vec![utterance(10, "yeah", 500, 800)]);
    let mut remote_pcm = samples(1_200);
    let mut local_pcm = samples(1_200);
    speech(&mut remote_pcm, 500, 800, 0.6, 0.0);
    speech(&mut local_pcm, 500, 800, 0.75, 2.2);
    (local, remote, local_pcm, remote_pcm)
}

fn quiet_independent_speech() -> (Transcript, Transcript, Vec<i16>, Vec<i16>) {
    let remote = transcript(vec![utterance(
        15,
        "please confirm the schedule",
        500,
        1500,
    )]);
    let local = transcript(vec![utterance(
        16,
        "please confirm the schedule",
        500,
        1500,
    )]);
    let mut remote_pcm = samples(2_000);
    let mut local_pcm = samples(2_000);
    speech(&mut remote_pcm, 500, 1500, 0.8, 0.0);
    independent_speech(&mut local_pcm, 500, 1500, 0.2);
    (local, remote, local_pcm, remote_pcm)
}

fn short_echo_window() -> (Transcript, Transcript, Vec<i16>, Vec<i16>) {
    let remote = transcript(vec![utterance(17, "hey", 500, 580)]);
    let local = transcript(vec![utterance(18, "hey", 600, 680)]);
    let mut remote_pcm = samples(1_000);
    speech(&mut remote_pcm, 500, 580, 0.65, 0.0);
    let local_pcm = echo_of(&remote_pcm, 100, 0.25);
    (local, remote, local_pcm, remote_pcm)
}

fn echo_starting_at_zero() -> (Transcript, Transcript, Vec<i16>, Vec<i16>) {
    let remote = transcript(vec![utterance(19, "good morning everyone", 500, 1500)]);
    let local = transcript(vec![utterance(20, "good morning everyone", 0, 1800)]);
    let mut remote_pcm = samples(2_200);
    speech(&mut remote_pcm, 500, 1500, 0.6, 0.0);
    let local_pcm = echo_of(&remote_pcm, 200, 0.25);
    (local, remote, local_pcm, remote_pcm)
}

fn below_silence_floor_echo() -> (Transcript, Transcript, Vec<i16>, Vec<i16>) {
    let remote = transcript(vec![utterance(21, "are you there", 500, 1500)]);
    let local = transcript(vec![utterance(22, "are you there", 600, 1600)]);
    let mut remote_pcm = samples(2_000);
    speech(&mut remote_pcm, 500, 1500, 0.6, 0.0);
    let local_pcm = echo_of(&remote_pcm, 100, 0.0005);
    (local, remote, local_pcm, remote_pcm)
}

fn uncertain_loud_echo() -> (Transcript, Transcript, Vec<i16>, Vec<i16>) {
    let remote = transcript(vec![utterance(
        13,
        "please send the report today",
        500,
        1500,
    )]);
    let local = transcript(vec![utterance(
        14,
        "please send the report today",
        600,
        1600,
    )]);
    let mut remote_pcm = samples(2_000);
    speech(&mut remote_pcm, 500, 1500, 0.6, 0.0);
    let local_pcm = echo_of(&remote_pcm, 100, 0.85);
    (local, remote, local_pcm, remote_pcm)
}

fn repeated_words() -> (Transcript, Transcript, Vec<i16>, Vec<i16>) {
    let remote = transcript(vec![utterance(11, "sounds good to me", 500, 1500)]);
    let local = transcript(vec![utterance(12, "sounds good to me", 1700, 2700)]);
    let mut remote_pcm = samples(3_200);
    let mut local_pcm = samples(3_200);
    speech(&mut remote_pcm, 500, 1500, 0.55, 0.0);
    speech(&mut local_pcm, 1700, 2700, 0.75, 2.4);
    (local, remote, local_pcm, remote_pcm)
}

fn run(
    (local, remote, local_pcm, remote_pcm): (Transcript, Transcript, Vec<i16>, Vec<i16>),
    config: &EchoConfig,
) -> Transcript {
    let mut local = local;
    mark_echo_utterances(&mut local, &remote, &local_pcm, &remote_pcm, config);
    local
}

#[test]
fn speakers_echo_is_marked_with_reason_and_speaker_preserved() {
    let result = run(speakers_echo(), &EchoConfig::default());
    let echo = result.utterances[0]
        .echo
        .as_ref()
        .expect("speaker echo should be marked");
    assert!(echo.reason.contains("remote"));
    assert!(
        echo.delay_ms >= 80 && echo.delay_ms <= 120,
        "delay {}",
        echo.delay_ms
    );
    assert!(echo.level_db < -6.0);
    assert!(echo.residual_ratio < 0.25);
    assert!(echo.text_similarity >= 0.8);
    assert_eq!(
        result.utterances[0].speaker.as_ref().unwrap().id,
        "local-speaker"
    );
}

#[test]
fn headphones_keep_matching_words() {
    let result = run(headphones_matching_words(), &EchoConfig::default());
    assert!(
        result.utterances[0].echo.is_none(),
        "{:?}",
        result.utterances[0].echo
    );
}

#[test]
fn quiet_independent_speech_same_words_is_kept_by_audio_residual() {
    let config = EchoConfig {
        max_level_db: 0.0,
        min_text_similarity: 0.0,
        ..EchoConfig::default()
    };
    let result = run(quiet_independent_speech(), &config);
    assert!(
        result.utterances[0].echo.is_none(),
        "quiet independent speech must not pass the residual/correlation gate: {:?}",
        result.utterances[0].echo
    );
}

#[test]
fn short_or_truncated_echo_window_is_kept() {
    let result = run(short_echo_window(), &EchoConfig::default());
    assert!(result.utterances[0].echo.is_none());
}

#[test]
fn echo_starting_at_zero_with_unsearchable_delay_is_kept() {
    let result = run(echo_starting_at_zero(), &EchoConfig::default());
    assert!(result.utterances[0].echo.is_none());
}

#[test]
fn echo_below_silence_floor_is_kept() {
    let result = run(below_silence_floor_echo(), &EchoConfig::default());
    assert!(result.utterances[0].echo.is_none());
}

#[test]
fn both_people_talking_at_once_keeps_words() {
    let result = run(overlapping_speech(), &EchoConfig::default());
    assert!(result.utterances[0].echo.is_none());
}

#[test]
fn short_echo_reply_is_marked() {
    let result = run(short_echo_reply(), &EchoConfig::default());
    assert!(result.utterances[0].echo.is_some());
}

#[test]
fn ambiguous_simultaneous_short_reply_is_kept() {
    let result = run(short_simultaneous_reply(), &EchoConfig::default());
    assert!(result.utterances[0].echo.is_none());
}

#[test]
fn one_person_repeating_the_other_keeps_words() {
    let result = run(repeated_words(), &EchoConfig::default());
    assert!(result.utterances[0].echo.is_none());
}

#[test]
fn config_rejects_non_conservative_or_out_of_range_values() {
    assert!(EchoConfig::default().validate().is_ok());
    assert!(
        EchoConfig {
            max_delay_ms: 10_000,
            ..EchoConfig::default()
        }
        .validate()
        .is_err()
    );
    assert!(
        EchoConfig {
            max_level_db: 3.0,
            ..EchoConfig::default()
        }
        .validate()
        .is_err()
    );
    assert!(
        EchoConfig {
            max_residual_ratio: 1.5,
            ..EchoConfig::default()
        }
        .validate()
        .is_err()
    );
    assert!(
        EchoConfig {
            min_text_similarity: -0.1,
            ..EchoConfig::default()
        }
        .validate()
        .is_err()
    );
    assert!(
        EchoConfig {
            min_envelope_correlation: 1.1,
            ..EchoConfig::default()
        }
        .validate()
        .is_err()
    );
    assert!(
        EchoConfig {
            text_window_ms: 60_000,
            ..EchoConfig::default()
        }
        .validate()
        .is_err()
    );
}

#[test]
fn default_thresholds_measure_false_removals_and_missed_echo_and_favour_keeping_words() {
    let config = EchoConfig::default();
    let scenarios = [
        (speakers_echo(), true, 6), // words, expected echo
        (headphones_matching_words(), false, 4),
        (overlapping_speech(), false, 5),
        (short_echo_reply(), true, 1),
        (short_simultaneous_reply(), false, 1),
        (repeated_words(), false, 4),
        (uncertain_loud_echo(), true, 5),
    ];
    let mut false_removed_words = 0;
    let mut missed_echo_words = 0;
    for (case, should_mark, words) in scenarios {
        let result = run(case, &config);
        let marked = result.utterances[0].echo.is_some();
        if marked && !should_mark {
            false_removed_words += words;
        }
        if !marked && should_mark {
            missed_echo_words += words;
        }
    }
    assert_eq!(
        false_removed_words, 0,
        "no non-echo words should be removed"
    );
    assert!(
        missed_echo_words > 0,
        "ambiguous loud echo stays in to favour keeping words"
    );
    assert!(false_removed_words <= missed_echo_words);
    assert!(
        missed_echo_words <= 5,
        "clear delayed attenuated echo should still be caught"
    );
}

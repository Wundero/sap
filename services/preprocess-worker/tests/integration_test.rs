use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use redis::cmd;
use redis::streams::{StreamReadOptions, StreamReadReply};
use sap_audio::io;
use sap_core::types::{JobId, KeytermEntry, SpeakerCountRange, TranscriptionRequest};
use sap_core::usage::{UsageAccumulator, UsageContext};
use sap_queue::messages::{DiarizeMessage, PreprocessMessage, TranscribeMessage};
use sap_queue::streams::{Q_DIARIZE, Q_PREPROCESS, Q_TRANSCRIBE_PRIMARY};
use sap_redis::producer::StreamProducer;

/// Connect to the local test Redis instance.
async fn redis_conn() -> ConnectionManager {
    let client = redis::Client::open("redis://127.0.0.1:6379/").expect("redis client");
    client
        .get_connection_manager()
        .await
        .expect("connection manager")
}

/// Seed the job hash with a `request_json` matching what the gateway stores.
async fn seed_request_json(
    conn: &mut ConnectionManager,
    job_id: JobId,
    audio_path: &str,
    num_speakers: u32,
    keyterms: &[&str],
) {
    let json = serde_json::json!({
        "audio_path": audio_path,
        "num_speakers": { "min": num_speakers, "max": num_speakers },
        "keyterms": keyterms,
    });
    let _: () = cmd("HSET")
        .arg(format!("job:{job_id}"))
        .arg("request_json")
        .arg(json.to_string())
        .query_async(conn)
        .await
        .expect("seed request_json");
}

/// Find the stream message for `job_id` and return its parsed payload,
/// skipping entries left behind by other jobs or prior test runs.
async fn read_for_job<T: serde::de::DeserializeOwned>(
    conn: &mut ConnectionManager,
    stream: &str,
    job_id: JobId,
) -> T {
    #[derive(serde::Deserialize)]
    struct Probe {
        job_id: JobId,
    }

    let opts = StreamReadOptions::default();
    let reply: StreamReadReply = conn
        .xread_options(&[stream], &["0-0"], &opts)
        .await
        .expect("xread");
    for key in &reply.keys {
        for id in &key.ids {
            let data: String = id.get("data").expect("data field");
            let probe: Probe = serde_json::from_str(&data).expect("probe job_id");
            if probe.job_id == job_id {
                return serde_json::from_str(&data).expect("deserialize");
            }
        }
    }
    panic!("no message for job {job_id} on stream {stream}");
}

/// Clean up Redis keys after a test.
async fn clean(conn: &mut ConnectionManager, keys: &[&str]) {
    for k in keys {
        let _: () = cmd("DEL").arg(k).query_async(conn).await.unwrap_or(());
    }
}

#[tokio::test]
async fn handler_detects_speech_writes_segments_and_fans_out() {
    // Given: synthetic WAV with speech-like audio
    let job_id = sap_core::types::JobId::new();
    let tmp = tempfile::tempdir().expect("tempdir");
    let shared_volume = tmp.path().to_str().expect("utf8 path");
    let audio_path = format!("{}/{}/original.wav", shared_volume, job_id);

    // Create the audio file directory and write the WAV
    std::fs::create_dir_all(format!("{}/{}", shared_volume, job_id)).expect("create job dir");
    let samples = io::generate_speech_like(16000, 0.5);
    io::write_wav(&audio_path, &samples, 16000).expect("write wav");

    let msg = PreprocessMessage {
        job_id,
        audio_path: audio_path.clone(),
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    // Redis connections
    let mut conn = redis_conn().await;
    let mut producer = StreamProducer::new(conn.clone());

    // Given: gateway stored the request params in the job hash
    seed_request_json(&mut conn, job_id, &audio_path, 3, &["AGI", "LLM"]).await;

    // When: process the message
    let result =
        preprocess_worker::handler::process(msg, shared_volume, &mut producer, &mut conn).await;

    // Then: handler succeeded
    assert!(result.is_ok(), "handler returned error: {:?}", result.err());

    // Then: VAD detected speech, segments written
    let segments_dir = format!("{}/{}/segments", shared_volume, job_id);
    let seg_files: Vec<_> = std::fs::read_dir(&segments_dir)
        .expect("segments dir exists")
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "wav"))
        .collect();
    assert!(
        !seg_files.is_empty(),
        "expected at least one segment WAV in {segments_dir}, got none"
    );

    // Then: job hash updated
    let job_key = format!("job:{}", job_id);
    let preprocess_done: String = cmd("HGET")
        .arg(&job_key)
        .arg("preprocess_done")
        .query_async(&mut conn)
        .await
        .expect("hget preprocess_done");
    assert_eq!(preprocess_done, "1");

    let segment_count: String = cmd("HGET")
        .arg(&job_key)
        .arg("segment_count")
        .query_async(&mut conn)
        .await
        .expect("hget segment_count");
    let count: usize = segment_count.parse().expect("segment_count is integer");
    assert_eq!(count, seg_files.len());

    // Then: per-segment bounds and SNR stored in job hash
    for n in 0..count {
        for field in ["start", "end", "snr"] {
            let field_key = format!("segment:{n}:{field}");
            let value: String = cmd("HGET")
                .arg(&job_key)
                .arg(&field_key)
                .query_async(&mut conn)
                .await
                .unwrap_or_else(|e| panic!("hget {field_key}: {e}"));
            value
                .parse::<f64>()
                .unwrap_or_else(|e| panic!("{field_key} is f64: {e}"));
        }
    }

    // Then: overall SNR stats stored (segments were detected)
    for field in ["overall_snr_min", "overall_snr_max", "overall_snr_avg"] {
        let value: String = cmd("HGET")
            .arg(&job_key)
            .arg(field)
            .query_async(&mut conn)
            .await
            .unwrap_or_else(|e| panic!("hget {field}: {e}"));
        value
            .parse::<f64>()
            .unwrap_or_else(|e| panic!("{field} is f64: {e}"));
    }

    // Then: downstream messages enqueued on q:diarize
    let diarize_msg: DiarizeMessage = read_for_job(&mut conn, Q_DIARIZE, job_id).await;
    assert_eq!(diarize_msg.job_id, job_id);
    assert_eq!(diarize_msg.audio_path, audio_path);
    assert_eq!(
        diarize_msg.num_speakers,
        Some(SpeakerCountRange {
            min: Some(3),
            max: Some(3)
        })
    );
    assert_eq!(
        diarize_msg.channels, None,
        "mono audio fans out with no per-channel diarization targets"
    );

    // Then: downstream messages enqueued on q:transcribe-primary
    let transcribe_msg: TranscribeMessage =
        read_for_job(&mut conn, Q_TRANSCRIBE_PRIMARY, job_id).await;
    assert_eq!(transcribe_msg.job_id, job_id);
    assert_eq!(transcribe_msg.audio_path, audio_path);
    assert_eq!(
        transcribe_msg.keyterms,
        Some(vec![
            KeytermEntry::Plain("AGI".into()),
            KeytermEntry::Plain("LLM".into())
        ])
    );
    assert_eq!(transcribe_msg.prompt, None);

    // Cleanup Redis keys
    clean(
        &mut conn,
        &[Q_DIARIZE, Q_TRANSCRIBE_PRIMARY, Q_PREPROCESS, &job_key],
    )
    .await;
}

#[tokio::test]
async fn handler_silence_produces_zero_segments_still_fans_out() {
    // Given: silent audio
    let job_id = sap_core::types::JobId::new();
    let tmp = tempfile::tempdir().expect("tempdir");
    let shared_volume = tmp.path().to_str().expect("utf8 path");
    let audio_path = format!("{}/{}/original.wav", shared_volume, job_id);

    std::fs::create_dir_all(format!("{}/{}", shared_volume, job_id)).expect("create job dir");
    let silence = io::generate_silence(16000, 0.5);
    io::write_wav(&audio_path, &silence, 16000).expect("write wav");

    let msg = PreprocessMessage {
        job_id,
        audio_path: audio_path.clone(),
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    let mut conn = redis_conn().await;
    let mut producer = StreamProducer::new(conn.clone());

    // Given: gateway stored the request params in the job hash
    seed_request_json(&mut conn, job_id, &audio_path, 2, &["quiet"]).await;

    // When
    let result =
        preprocess_worker::handler::process(msg, shared_volume, &mut producer, &mut conn).await;

    // Then: handler succeeded
    assert!(result.is_ok(), "handler returned error: {:?}", result.err());

    // Then: zero segments detected, segment_count=0 in hash
    let job_key = format!("job:{}", job_id);
    let preprocess_done: String = cmd("HGET")
        .arg(&job_key)
        .arg("preprocess_done")
        .query_async(&mut conn)
        .await
        .expect("hget preprocess_done");
    assert_eq!(preprocess_done, "1");

    let segment_count: String = cmd("HGET")
        .arg(&job_key)
        .arg("segment_count")
        .query_async(&mut conn)
        .await
        .expect("hget segment_count");
    assert_eq!(segment_count, "0");

    // Then: no per-segment or overall SNR fields for zero segments
    let seg_snr: Option<String> = cmd("HGET")
        .arg(&job_key)
        .arg("segment:0:snr")
        .query_async(&mut conn)
        .await
        .expect("hget segment:0:snr");
    assert!(seg_snr.is_none(), "expected no segment:0:snr field");

    let overall_min: Option<String> = cmd("HGET")
        .arg(&job_key)
        .arg("overall_snr_min")
        .query_async(&mut conn)
        .await
        .expect("hget overall_snr_min");
    assert!(overall_min.is_none(), "expected no overall_snr_min field");

    // Then: downstream messages STILL enqueued (0 segments is valid)
    let diarize_msg: DiarizeMessage = read_for_job(&mut conn, Q_DIARIZE, job_id).await;
    assert_eq!(diarize_msg.job_id, job_id);
    assert_eq!(
        diarize_msg.num_speakers,
        Some(SpeakerCountRange {
            min: Some(2),
            max: Some(2)
        })
    );

    let transcribe_msg: TranscribeMessage =
        read_for_job(&mut conn, Q_TRANSCRIBE_PRIMARY, job_id).await;
    assert_eq!(transcribe_msg.job_id, job_id);
    assert_eq!(
        transcribe_msg.keyterms,
        Some(vec![KeytermEntry::Plain("quiet".into())])
    );
    assert_eq!(transcribe_msg.prompt, None);

    clean(&mut conn, &[Q_DIARIZE, Q_TRANSCRIBE_PRIMARY, &job_key]).await;
}

/// Read the most recent message data payload from a stream.
async fn read_latest_data(conn: &mut ConnectionManager, stream: &str) -> String {
    let raw: redis::Value = cmd("XREVRANGE")
        .arg(stream)
        .arg("+")
        .arg("-")
        .arg("COUNT")
        .arg(10)
        .query_async(conn)
        .await
        .expect("xrevrange");
    let redis::Value::Bulk(entries) = raw else {
        panic!("no messages in {stream}");
    };
    for entry in entries {
        let redis::Value::Bulk(parts) = entry else {
            continue;
        };
        let Some(redis::Value::Bulk(fields)) = parts.get(1) else {
            continue;
        };
        if let Some(data) = fields.chunks(2).find_map(|kv| match kv {
            [redis::Value::Data(key), redis::Value::Data(value)] if key == b"data" => {
                Some(String::from_utf8_lossy(value).into_owned())
            }
            _ => None,
        }) {
            return data;
        }
    }
    panic!("no data field in {stream} messages");
}

#[tokio::test]
async fn handler_stores_segment_metadata_and_propagates_request_hints() {
    // Given: synthetic audio (sine wave + silence tail) and a stored request
    let job_id = sap_core::types::JobId::new();
    let tmp = tempfile::tempdir().expect("tempdir");
    let shared_volume = tmp.path().to_str().expect("utf8 path");
    let audio_path = format!("{}/{}/original.wav", shared_volume, job_id);
    std::fs::create_dir_all(format!("{}/{}", shared_volume, job_id)).expect("create job dir");

    let mut samples = io::generate_sine_wave(440.0, 16_000, 0.5);
    samples.extend(io::generate_silence(16_000, 0.5));
    io::write_wav(&audio_path, &samples, 16_000).expect("write wav");

    let mut conn = redis_conn().await;
    let job_key = format!("job:{}", job_id);

    let request = TranscriptionRequest {
        audio_path: audio_path.clone(),
        num_speakers: Some(SpeakerCountRange {
            min: Some(2),
            max: Some(2),
        }),
        keyterms: Some(vec![
            KeytermEntry::Plain("AGI".into()),
            KeytermEntry::Group {
                keys: vec!["CBT".into(), "see BT".into()],
            },
        ]),
        language: Some("en".to_string()),
        webhook_url: None,
        escalation_width: Some(1),
        escalation_threshold: Some(0.2),
        snr_threshold: Some(10.0),
        qa_flag_threshold: None,
        speaker_source: None,
        prompt: Some("A medical review meeting.".into()),
        find_replace: None,
        mode: None,
        filter_filler_words: false,
        speaker_labels: None,
        replace_labels_in_transcript: true,
        channel_speakers: None,
        external_id: None,
        metadata: None,
    };
    let _: () = cmd("HSET")
        .arg(&job_key)
        .arg("request_json")
        .arg(serde_json::to_string(&request).expect("serialize request"))
        .query_async(&mut conn)
        .await
        .expect("hset request_json");

    let msg = PreprocessMessage {
        job_id,
        audio_path: audio_path.clone(),
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    let mut producer = StreamProducer::new(conn.clone());

    // When: process the message
    let result =
        preprocess_worker::handler::process(msg, shared_volume, &mut producer, &mut conn).await;

    // Then: handler succeeded and per-segment metadata is stored
    assert!(result.is_ok(), "handler returned error: {:?}", result.err());

    let start: f64 = cmd("HGET")
        .arg(&job_key)
        .arg("segment:0:start")
        .query_async::<_, String>(&mut conn)
        .await
        .expect("hget segment:0:start")
        .parse()
        .expect("segment:0:start is f64");
    let end: f64 = cmd("HGET")
        .arg(&job_key)
        .arg("segment:0:end")
        .query_async::<_, String>(&mut conn)
        .await
        .expect("hget segment:0:end")
        .parse()
        .expect("segment:0:end is f64");
    assert!(
        start.is_finite(),
        "segment start must be finite, got {start}"
    );
    assert!(end.is_finite(), "segment end must be finite, got {end}");
    assert!(end > start, "segment end {end} must exceed start {start}");

    let seg_snr: f64 = cmd("HGET")
        .arg(&job_key)
        .arg("segment:0:snr")
        .query_async::<_, String>(&mut conn)
        .await
        .expect("hget segment:0:snr")
        .parse()
        .expect("segment:0:snr is f64");
    assert!(
        seg_snr.is_finite(),
        "segment SNR must be finite, got {seg_snr}"
    );

    let overall_avg: f64 = cmd("HGET")
        .arg(&job_key)
        .arg("overall_snr_avg")
        .query_async::<_, String>(&mut conn)
        .await
        .expect("hget overall_snr_avg")
        .parse()
        .expect("overall_snr_avg is f64");
    assert!(
        overall_avg.is_finite(),
        "overall SNR avg must be finite, got {overall_avg}"
    );

    // Then: fan-out carries the stored request hints
    let diarize_data = read_latest_data(&mut conn, Q_DIARIZE).await;
    let diarize_msg: DiarizeMessage =
        serde_json::from_str(&diarize_data).expect("deserialize diarize");
    assert_eq!(
        diarize_msg.num_speakers,
        Some(SpeakerCountRange {
            min: Some(2),
            max: Some(2)
        })
    );

    let transcribe_data = read_latest_data(&mut conn, Q_TRANSCRIBE_PRIMARY).await;
    let transcribe_msg: TranscribeMessage =
        serde_json::from_str(&transcribe_data).expect("deserialize transcribe");
    assert_eq!(
        transcribe_msg.keyterms,
        Some(vec![
            KeytermEntry::Plain("AGI".into()),
            KeytermEntry::Group {
                keys: vec!["CBT".into(), "see BT".into()],
            },
        ])
    );
    assert_eq!(
        transcribe_msg.prompt,
        Some("A medical review meeting.".to_string())
    );

    clean(&mut conn, &[Q_DIARIZE, Q_TRANSCRIBE_PRIMARY, &job_key]).await;
}

#[tokio::test]
async fn stereo_audio_splits_into_per_channel_diarize_targets() {
    let job_id = sap_core::types::JobId::new();
    let tmp = tempfile::tempdir().expect("tempdir");
    let shared_volume = tmp.path().to_str().expect("utf8 path");
    let audio_path = format!("{}/{}/original.wav", shared_volume, job_id);
    std::fs::create_dir_all(format!("{}/{}", shared_volume, job_id)).expect("create job dir");

    // Write a stereo WAV inline: identical speech-like content on both channels.
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 16000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let samples = io::generate_speech_like(16000, 0.5);
    {
        let mut writer = hound::WavWriter::create(&audio_path, spec).expect("create stereo wav");
        for &s in &samples {
            let v = (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
            writer.write_sample(v).expect("left sample");
            writer.write_sample(v).expect("right sample");
        }
        writer.finalize().expect("finalize stereo wav");
    }

    let msg = PreprocessMessage {
        job_id,
        audio_path: audio_path.clone(),
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    let mut conn = redis_conn().await;
    let mut producer = StreamProducer::new(conn.clone());

    // Seed request_json with per-channel speaker-count bounds.
    let request_json = serde_json::json!({
        "audio_path": audio_path,
        "num_speakers": { "min": 4, "max": 4 },
        "channel_speakers": [
            { "num_speakers": { "min": 1, "max": 1 } },
            { "num_speakers": { "min": 2, "max": 2 } }
        ]
    });
    let _: () = cmd("HSET")
        .arg(format!("job:{job_id}"))
        .arg("request_json")
        .arg(request_json.to_string())
        .query_async(&mut conn)
        .await
        .expect("seed request_json");

    let result =
        preprocess_worker::handler::process(msg, shared_volume, &mut producer, &mut conn).await;
    assert!(result.is_ok(), "handler returned error: {:?}", result.err());

    // Then: two channel files written, no third.
    let channels_dir = format!("{}/{}/channels", shared_volume, job_id);
    assert!(
        std::path::Path::new(&format!("{channels_dir}/ch_0.wav")).exists(),
        "ch_0.wav written"
    );
    assert!(
        std::path::Path::new(&format!("{channels_dir}/ch_1.wav")).exists(),
        "ch_1.wav written"
    );
    assert!(
        !std::path::Path::new(&format!("{channels_dir}/ch_2.wav")).exists(),
        "no spurious ch_2.wav"
    );

    // Then: DiarizeMessage carries per-channel targets with per-channel bounds.
    let diarize_msg: DiarizeMessage = read_for_job(&mut conn, Q_DIARIZE, job_id).await;
    assert_eq!(
        diarize_msg.num_speakers,
        Some(SpeakerCountRange {
            min: Some(4),
            max: Some(4)
        }),
        "top-level num_speakers preserved"
    );
    let channels = diarize_msg.channels.expect("channels populated");
    assert_eq!(channels.len(), 2);
    assert_eq!(channels[0].audio_path, format!("{channels_dir}/ch_0.wav"));
    assert_eq!(
        channels[0].num_speakers,
        Some(SpeakerCountRange {
            min: Some(1),
            max: Some(1)
        })
    );
    assert_eq!(channels[1].audio_path, format!("{channels_dir}/ch_1.wav"));
    assert_eq!(
        channels[1].num_speakers,
        Some(SpeakerCountRange {
            min: Some(2),
            max: Some(2)
        })
    );

    // Then: transcribe fan-out still targets the original audio path.
    let transcribe_msg: TranscribeMessage =
        read_for_job(&mut conn, Q_TRANSCRIBE_PRIMARY, job_id).await;
    assert_eq!(transcribe_msg.audio_path, audio_path);

    clean(
        &mut conn,
        &[Q_DIARIZE, Q_TRANSCRIBE_PRIMARY, &format!("job:{job_id}")],
    )
    .await;
}

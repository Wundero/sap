use std::process::Command;

use serde_json::{Value, json};

fn golden_manifest() -> Value {
    json!({
        "schema": 2,
        "version": "golden-v1",
        "sources": {"synthetic": {"allowed_uses": ["evaluation"]}},
        "items": [
            {
                "id": "clinical-1",
                "domain": "clinical",
                "session": "s-clinical",
                "split": "test",
                "access": "restricted",
                "origin": "natural",
                "source_id": "synthetic",
                "speaker_count": 1,
                "tags": {
                    "length": "short",
                    "noise": "clean",
                    "extra": {
                        "clinical_entity": ["chest pain"],
                        "recording_source": ["synthetic"]
                    }
                },
                "audio": {
                    "path": "audio/clinical-1.wav",
                    "sha256": "a".repeat(64)
                },
                "source": {
                    "description": "synthetic golden fixture",
                    "url": "https://example.test/golden"
                },
                "license": {
                    "spdx": "LicenseRef-synthetic",
                    "url": "",
                    "attribution": "Synthetic golden fixture"
                },
                "reference": {
                    "kind": "human_verified",
                    "segments": [{
                        "language": "en",
                        "text": "chest pain",
                        "speaker": "A",
                        "start_ms": 0,
                        "end_ms": 1000,
                        "words": [
                            {"text": "chest", "start_ms": 0, "end_ms": 500},
                            {"text": "pain", "start_ms": 500, "end_ms": 1000}
                        ]
                    }]
                }
            },
            {
                "id": "misc-1",
                "domain": "misc",
                "session": "s-misc",
                "split": "test",
                "access": "restricted",
                "origin": "natural",
                "source_id": "synthetic",
                "speaker_count": 1,
                "tags": {"length": "short", "noise": "clean"},
                "audio": {
                    "path": "audio/misc-1.wav",
                    "sha256": "b".repeat(64)
                },
                "source": {
                    "description": "synthetic golden fixture",
                    "url": "https://example.test/golden"
                },
                "license": {
                    "spdx": "LicenseRef-synthetic",
                    "url": "",
                    "attribution": "Synthetic golden fixture"
                },
                "reference": {
                    "kind": "human_verified",
                    "segments": [{
                        "language": "en",
                        "text": "hello world",
                        "start_ms": 0,
                        "end_ms": 1000,
                        "words": [
                            {"text": "hello", "start_ms": 0, "end_ms": 500},
                            {"text": "world", "start_ms": 500, "end_ms": 1000}
                        ]
                    }]
                }
            }
        ]
    })
}

fn run(commit: &str, name: &str, clinical: &str, misc: &str, latency: u64) -> Value {
    json!({
        "corpus_version": "golden-v1",
        "corpus_commit": commit,
        "window_ms": 30000,
        "settings": null,
        "stage": "asr",
        "mode": "single",
        "language_mode": "given",
        "models": [{
            "name": name,
            "kind": "onnx_asr",
            "version": "1.0.0",
            "url": "http://127.0.0.1:9",
            "weight": 1.0
        }],
        "allowed_uses": {
            "clinical-1": {"source_id": "synthetic", "allowed_uses": ["evaluation"]},
            "misc-1": {"source_id": "synthetic", "allowed_uses": ["evaluation"]}
        },
        "systems": {
            name: {
                "clinical-1": {
                    "transcript": clinical,
                    "chunks": [],
                    "latency_ms": latency,
                    "audio_ms": 1000
                },
                "misc-1": {
                    "transcript": misc,
                    "chunks": [],
                    "latency_ms": latency,
                    "audio_ms": 1000
                }
            }
        },
        "diarization": {
            "diarizer": {
                "clinical-1": {"turns": [{"start_ms": 0, "end_ms": 1000, "speaker": "A"}], "latency_ms": latency, "audio_ms": 1000},
                "misc-1": {"turns": [{"start_ms": 0, "end_ms": 1000, "speaker": "A"}], "latency_ms": latency, "audio_ms": 1000}
            }
        }
    })
}

#[test]
fn sap_eval_compares_same_golden_commit_and_fails_on_regression() {
    let directory = std::env::temp_dir().join(format!("sap-eval-gate-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    let golden_bytes = serde_json::to_vec_pretty(&golden_manifest()).unwrap();
    let commit = sap_server::upload::sha256_hex(&golden_bytes);
    let golden_path = directory.join("golden.json");
    std::fs::write(&golden_path, &golden_bytes).unwrap();
    let thresholds_path = directory.join("thresholds.json");
    std::fs::write(
        &thresholds_path,
        serde_json::to_vec_pretty(&json!({
            "wer": {"max": 0.2, "max_regression": 0.05},
            "clinical_entity_recall": {"min": 1.0},
            "diarization_error_rate": {"max": 0.1, "max_regression": 0.0},
            "latency_ms": {"max": 2000, "max_regression": 100}
        }))
        .unwrap(),
    )
    .unwrap();
    let candidate_path = directory.join("candidate.json");
    let current_path = directory.join("current.json");
    std::fs::write(
        &candidate_path,
        serde_json::to_vec_pretty(&run(&commit, "candidate", "chest pain", "hello world", 850))
            .unwrap(),
    )
    .unwrap();
    std::fs::write(
        &current_path,
        serde_json::to_vec_pretty(&run(&commit, "current", "chest pain", "hello world", 800))
            .unwrap(),
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_sap"))
        .args([
            "eval",
            "--golden",
            golden_path.to_str().unwrap(),
            "--candidate",
            candidate_path.to_str().unwrap(),
            "--current",
            current_path.to_str().unwrap(),
            "--thresholds",
            thresholds_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("PASSED"));
    assert!(stdout.contains("clinical_entity_recall"));

    let regressed_path = directory.join("regressed.json");
    std::fs::write(
        &regressed_path,
        serde_json::to_vec_pretty(&run(&commit, "candidate", "pain", "hello wrong", 5000)).unwrap(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_sap"))
        .args([
            "eval",
            "--golden",
            golden_path.to_str().unwrap(),
            "--candidate",
            regressed_path.to_str().unwrap(),
            "--current",
            current_path.to_str().unwrap(),
            "--thresholds",
            thresholds_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("FAILED"));
    assert!(stderr.contains("clinical_entity_recall"));

    let mismatch_path = directory.join("mismatch.json");
    std::fs::write(
        &mismatch_path,
        serde_json::to_vec_pretty(&run(
            &"0".repeat(64),
            "candidate",
            "chest pain",
            "hello world",
            800,
        ))
        .unwrap(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_sap"))
        .args([
            "eval",
            "--golden",
            golden_path.to_str().unwrap(),
            "--candidate",
            mismatch_path.to_str().unwrap(),
            "--current",
            current_path.to_str().unwrap(),
            "--thresholds",
            thresholds_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("commit"));
    let _ = std::fs::remove_dir_all(directory);
}

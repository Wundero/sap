//! Shared model usage contract coverage across bundled services.

use std::path::PathBuf;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn bundled_services_implement_or_parse_the_versioned_usage_contract() {
    let root = repo_root();
    for service in ["onnx-whisper", "onnx-parakeet", "onnx-diarization"] {
        let handler =
            std::fs::read_to_string(root.join("services").join(service).join("src/handler.rs"))
                .unwrap_or_else(|_| panic!("missing handler for {service}"));
        assert!(
            handler.contains("ModelUsageReport"),
            "{service} lacks usage report"
        );
        assert!(
            handler.contains("ErrorResponse"),
            "{service} lacks failed-response usage"
        );
        assert!(
            handler.contains("record_server_operation_report"),
            "{service} does not record usage metrics"
        );
    }
    for service in ["vllm-qwen3-asr", "vllm-qwen3-tts", "torch-chatterbox"] {
        let telemetry =
            std::fs::read_to_string(root.join("services").join(service).join("telemetry.py"))
                .unwrap_or_else(|_| panic!("missing telemetry for {service}"));
        assert!(telemetry.contains("MODEL_USAGE_CONTRACT_VERSION"));
        assert!(telemetry.contains("UsageTracker"));
        let serve = std::fs::read_to_string(root.join("services").join(service).join("serve.py"))
            .unwrap_or_else(|_| panic!("missing serve.py for {service}"));
        assert!(
            serve.contains("x-sap-usage-stream") || serve.contains("estimate_usage_report"),
            "{service} does not report contract usage on responses/failures"
        );
    }
    for (crate_dir, marker) in [
        ("crates/sap-candle", "measure_in_process"),
        ("crates/sap-tinyasr", "measure_in_process"),
        ("crates/sap-gpu-worker", "service_tracker"),
        ("crates/sap-processing", "fail_with_usage"),
        ("crates/sap-processing", "success_with_usage"),
    ] {
        let mut found = false;
        for entry in walk(root.join(crate_dir).join("src")) {
            if let Ok(text) = std::fs::read_to_string(entry)
                && text.contains(marker)
            {
                found = true;
                break;
            }
        }
        assert!(found, "{crate_dir} lacks {marker}");
    }
}

fn walk(path: PathBuf) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Ok(entries) = std::fs::read_dir(path) else {
        return files;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(walk(path));
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
    files
}

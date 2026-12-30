//! CPU model and runtime feature detection for startup logging.

/// Detected CPU architecture, model, runtime features, and logical CPU count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuInfo {
    /// Rust target architecture name, for example `x86_64` or `aarch64`.
    pub architecture: String,
    /// Human-readable CPU model or ARM implementer/part identifiers.
    pub model: String,
    /// CPU features detected at runtime by the standard library.
    pub features: Vec<String>,
    /// Logical CPUs available to this process.
    pub logical_cpus: usize,
}

impl CpuInfo {
    /// Detects the current CPU model, architecture, features, and logical CPU count.
    #[must_use]
    pub fn detect() -> Self {
        let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
        let logical_cpus = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(1);
        Self::detect_from(
            &cpuinfo,
            std::env::consts::ARCH,
            runtime_features(),
            logical_cpus,
        )
    }

    fn detect_from(
        cpuinfo: &str,
        architecture: &str,
        features: Vec<String>,
        logical_cpus: usize,
    ) -> Self {
        Self {
            architecture: architecture.to_owned(),
            model: cpu_model(cpuinfo),
            features,
            logical_cpus,
        }
    }
}

/// Detects and logs the current CPU information at startup.
pub fn log_startup() -> CpuInfo {
    let info = CpuInfo::detect();
    tracing::info!(
        architecture = %info.architecture,
        cpu = %info.model,
        logical_cpus = info.logical_cpus,
        features = ?info.features,
        "CPU detected"
    );
    info
}

fn cpuinfo_field<'a>(cpuinfo: &'a str, key: &str) -> Option<&'a str> {
    cpuinfo.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if !name.trim().eq_ignore_ascii_case(key) {
            return None;
        }
        let value = value.trim();
        (!value.is_empty()).then_some(value)
    })
}

fn cpu_model(cpuinfo: &str) -> String {
    for key in ["model name", "Hardware", "Model"] {
        if let Some(value) = cpuinfo_field(cpuinfo, key) {
            return value.to_owned();
        }
    }
    let implementer = cpuinfo_field(cpuinfo, "CPU implementer");
    let part = cpuinfo_field(cpuinfo, "CPU part");
    match (implementer, part) {
        (Some(implementer), Some(part)) => match arm_part_name(part) {
            Some(name) => format!("{name} (implementer {implementer}, part {part})"),
            None => format!("ARM implementer {implementer} part {part}"),
        },
        _ => "unknown".to_owned(),
    }
}

fn arm_part_name(part: &str) -> Option<&'static str> {
    match part
        .trim()
        .trim_start_matches("0x")
        .trim_start_matches("0X")
        .to_ascii_lowercase()
        .as_str()
    {
        "d0c" => Some("Neoverse-N1 (Graviton2)"),
        "d40" => Some("Neoverse-V1 (Graviton3)"),
        "d4f" => Some("Neoverse-V2 (Graviton4)"),
        _ => None,
    }
}

#[cfg(target_arch = "x86_64")]
fn runtime_features() -> Vec<String> {
    let mut features = Vec::new();
    if std::arch::is_x86_feature_detected!("sse2") {
        features.push("sse2".to_owned());
    }
    if std::arch::is_x86_feature_detected!("sse4.2") {
        features.push("sse4.2".to_owned());
    }
    if std::arch::is_x86_feature_detected!("avx") {
        features.push("avx".to_owned());
    }
    if std::arch::is_x86_feature_detected!("avx2") {
        features.push("avx2".to_owned());
    }
    if std::arch::is_x86_feature_detected!("fma") {
        features.push("fma".to_owned());
    }
    if std::arch::is_x86_feature_detected!("aes") {
        features.push("aes".to_owned());
    }
    if std::arch::is_x86_feature_detected!("sha") {
        features.push("sha".to_owned());
    }
    if std::arch::is_x86_feature_detected!("avx512f") {
        features.push("avx512f".to_owned());
    }
    if std::arch::is_x86_feature_detected!("avx512bw") {
        features.push("avx512bw".to_owned());
    }
    if std::arch::is_x86_feature_detected!("avx512vl") {
        features.push("avx512vl".to_owned());
    }
    features
}

#[cfg(target_arch = "aarch64")]
fn runtime_features() -> Vec<String> {
    let mut features = Vec::new();
    if std::arch::is_aarch64_feature_detected!("neon") {
        features.push("neon".to_owned());
    }
    if std::arch::is_aarch64_feature_detected!("fp16") {
        features.push("fp16".to_owned());
    }
    if std::arch::is_aarch64_feature_detected!("sve") {
        features.push("sve".to_owned());
    }
    if std::arch::is_aarch64_feature_detected!("sve2") {
        features.push("sve2".to_owned());
    }
    if std::arch::is_aarch64_feature_detected!("i8mm") {
        features.push("i8mm".to_owned());
    }
    if std::arch::is_aarch64_feature_detected!("bf16") {
        features.push("bf16".to_owned());
    }
    if std::arch::is_aarch64_feature_detected!("dotprod") {
        features.push("dotprod".to_owned());
    }
    if std::arch::is_aarch64_feature_detected!("aes") {
        features.push("aes".to_owned());
    }
    if std::arch::is_aarch64_feature_detected!("sha2") {
        features.push("sha2".to_owned());
    }
    if std::arch::is_aarch64_feature_detected!("crc") {
        features.push("crc".to_owned());
    }
    features
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn runtime_features() -> Vec<String> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    const X86_CPUINFO: &str = "\
processor\t: 0
vendor_id\t: AuthenticAMD
model name\t: AMD EPYC 7R13 Processor
flags\t\t: fpu sse sse2 avx avx2
";

    const GRAVITON2_CPUINFO: &str = "\
processor\t: 0
BogoMIPS\t: 50.00
Features\t: fp asimd evtstrm aes pmull sha1 sha2 crc32 atomics
CPU implementer\t: 0x41
CPU architecture: 8
CPU variant\t: 0x3
CPU part\t: 0xd0c
";

    #[test]
    fn reads_x86_model_name() {
        let info = CpuInfo::detect_from(X86_CPUINFO, "x86_64", vec!["avx2".into()], 16);
        assert_eq!(info.model, "AMD EPYC 7R13 Processor");
        assert_eq!(info.architecture, "x86_64");
        assert_eq!(info.features, vec!["avx2"]);
        assert_eq!(info.logical_cpus, 16);
    }

    #[test]
    fn names_common_graviton_parts() {
        for (part, expected) in [
            ("0xd0c", "Graviton2"),
            ("0xd40", "Graviton3"),
            ("0xd4f", "Graviton4"),
        ] {
            let cpuinfo = GRAVITON2_CPUINFO.replace("0xd0c", part);
            let info = CpuInfo::detect_from(&cpuinfo, "aarch64", vec!["neon".into()], 4);
            assert!(info.model.contains(expected), "{}", info.model);
            assert!(info.model.contains("0x41"), "{}", info.model);
            assert!(info.model.contains(part), "{}", info.model);
        }
    }

    #[test]
    fn falls_back_to_raw_arm_identifiers() {
        let cpuinfo = GRAVITON2_CPUINFO.replace("0xd0c", "0x999");
        let info = CpuInfo::detect_from(&cpuinfo, "aarch64", vec![], 2);
        assert!(info.model.contains("0x41"));
        assert!(info.model.contains("0x999"));
    }

    #[test]
    fn prefers_hardware_line_when_model_name_is_missing() {
        let cpuinfo = "processor : 0\nHardware : AWS Graviton Processor\nCPU implementer : 0x41\nCPU part : 0xd0c\n";
        let info = CpuInfo::detect_from(cpuinfo, "aarch64", vec![], 4);
        assert_eq!(info.model, "AWS Graviton Processor");
    }

    #[test]
    fn detects_current_architecture() {
        let info = CpuInfo::detect();
        assert_eq!(info.architecture, std::env::consts::ARCH);
        assert!(info.logical_cpus >= 1);
    }
}

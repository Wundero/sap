//! Command-line entry point for corpus validation and ASR evaluation.

fn init_tracing() {
    let filter = std::env::var("SAP_LOG_FILTER")
        .or_else(|_| std::env::var("RUST_LOG"))
        .unwrap_or_else(|_| "info".to_owned());
    let filter = tracing_subscriber::EnvFilter::try_new(filter).unwrap_or_else(|error| {
        eprintln!("invalid log filter: {error}");
        tracing_subscriber::EnvFilter::new("info")
    });
    let format = std::env::var("SAP_LOG_FORMAT").unwrap_or_else(|_| "text".to_owned());
    if format.eq_ignore_ascii_case("json") {
        tracing_subscriber::fmt()
            .json()
            .with_env_filter(filter)
            .init();
    } else {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    }
}

#[tokio::main]
async fn main() {
    init_tracing();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match sap_asr_eval::cli::execute(&args).await {
        Ok(output) => print!("{output}"),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}

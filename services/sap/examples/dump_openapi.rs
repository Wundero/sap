fn main() {
    let document = match std::env::args().nth(1).as_deref() {
        Some("admin") => sap_server::openapi::admin_document(),
        _ => sap_server::openapi::public_document(),
    };
    println!(
        "{}",
        serde_json::to_string_pretty(&document).expect("OpenAPI serializes")
    );
}

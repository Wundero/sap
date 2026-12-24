//! Rendered Swagger UI pages for the public and admin OpenAPI documents.

use axum::response::Html;

const PUBLIC_DOCS: &str = include_str!("docs/public.html");
const ADMIN_DOCS: &str = include_str!("docs/admin.html");

pub(crate) async fn public_docs() -> Html<&'static str> {
    Html(PUBLIC_DOCS)
}

pub(crate) async fn admin_docs() -> Html<&'static str> {
    Html(ADMIN_DOCS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn public_and_admin_pages_point_at_separate_documents() {
        let public = public_docs().await.0;
        let admin = admin_docs().await.0;
        assert!(public.contains("/openapi/public.json"));
        assert!(!public.contains("/openapi/admin.json"));
        assert!(admin.contains("/openapi/admin.json"));
        assert!(!admin.contains("/openapi/public.json"));
    }
}

//! Rendered Swagger UI pages and self-hosted Swagger UI assets.

use axum::http::header;
use axum::response::{Html, IntoResponse};

const PUBLIC_DOCS: &str = include_str!("docs/public.html");
const ADMIN_DOCS: &str = include_str!("docs/admin.html");
const SWAGGER_CSS: &str = include_str!("docs/assets/swagger-ui.css");
const SWAGGER_BUNDLE: &str = include_str!("docs/assets/swagger-ui-bundle.js");

pub(crate) async fn public_docs() -> Html<&'static str> {
    Html(PUBLIC_DOCS)
}

pub(crate) async fn admin_docs() -> Html<&'static str> {
    Html(ADMIN_DOCS)
}

pub(crate) async fn swagger_css() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        SWAGGER_CSS,
    )
}

pub(crate) async fn swagger_bundle() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        SWAGGER_BUNDLE,
    )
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

    #[tokio::test]
    async fn docs_use_self_hosted_swagger_assets() {
        for page in [PUBLIC_DOCS, ADMIN_DOCS] {
            assert!(!page.contains("cdn.jsdelivr.net"));
            assert!(page.contains("/docs/assets/swagger-ui.css"));
            assert!(page.contains("/docs/assets/swagger-ui-bundle.js"));
        }
        assert!(SWAGGER_CSS.len() > 1000);
        assert!(SWAGGER_BUNDLE.len() > 10000);
        let css = swagger_css().await.into_response();
        assert_eq!(
            css.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/css; charset=utf-8"
        );
        let bundle = swagger_bundle().await.into_response();
        assert_eq!(
            bundle.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/javascript; charset=utf-8"
        );
    }
}

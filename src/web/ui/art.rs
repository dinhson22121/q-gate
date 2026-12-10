use axum::Router;
use axum::extract::Path;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;

const CACHE: &str = "public, max-age=604800";

const ART: &[(&str, &[u8])] = &[
    ("hero.jpg", include_bytes!("assets/art/hero.jpg")),
    ("hero-night.jpg", include_bytes!("assets/art/hero-night.jpg")),
    ("side.jpg", include_bytes!("assets/art/side.jpg")),
    ("side-night.jpg", include_bytes!("assets/art/side-night.jpg")),
    ("logo.jpg", include_bytes!("assets/art/logo.jpg")),
    ("logo-night.jpg", include_bytes!("assets/art/logo-night.jpg")),
];

pub fn router() -> Router {
    Router::new().route("/ui/art/{name}", get(serve))
}

async fn serve(Path(name): Path<String>) -> Response {
    match ART.iter().find(|(file, _)| *file == name) {
        Some((_, bytes)) => {
            ([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, CACHE)], *bytes).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    async fn get_art(name: &str) -> Response {
        serve(Path(name.to_string())).await
    }

    #[tokio::test]
    async fn serves_every_embedded_image_as_cached_jpeg() {
        for (name, bytes) in ART {
            let response = get_art(name).await;
            assert_eq!(response.status(), StatusCode::OK, "{name}");
            assert_eq!(response.headers()[header::CONTENT_TYPE], "image/jpeg");
            assert_eq!(response.headers()[header::CACHE_CONTROL], CACHE);
            assert_eq!(to_bytes(response.into_body(), usize::MAX).await.unwrap().as_ref(), *bytes);
            assert!(bytes.starts_with(&[0xFF, 0xD8]), "{name} is a JPEG");
        }
    }

    #[tokio::test]
    async fn unknown_or_traversing_names_are_not_found() {
        for name in ["missing.jpg", "../secret", "hero.png", ""] {
            assert_eq!(get_art(name).await.status(), StatusCode::NOT_FOUND, "{name}");
        }
    }

    #[test]
    fn router_builds() {
        let _ = router();
    }
}

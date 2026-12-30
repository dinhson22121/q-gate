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
    ("leaf.png", include_bytes!("assets/art/leaf.png")),
    ("firefly.png", include_bytes!("assets/art/firefly.png")),
    ("git.png", include_bytes!("assets/art/git.png")),
    ("git-night.png", include_bytes!("assets/art/git-night.png")),
    ("empty-repos.jpg", include_bytes!("assets/art/empty-repos.jpg")),
    ("empty-repos-night.jpg", include_bytes!("assets/art/empty-repos-night.jpg")),
    ("empty-runs.jpg", include_bytes!("assets/art/empty-runs.jpg")),
    ("empty-runs-night.jpg", include_bytes!("assets/art/empty-runs-night.jpg")),
    ("empty-rulebook.jpg", include_bytes!("assets/art/empty-rulebook.jpg")),
    ("empty-rulebook-night.jpg", include_bytes!("assets/art/empty-rulebook-night.jpg")),
    ("empty-eval.jpg", include_bytes!("assets/art/empty-eval.jpg")),
    ("empty-eval-night.jpg", include_bytes!("assets/art/empty-eval-night.jpg")),
    ("folder.svg", include_bytes!("assets/art/folder.svg")),
];

fn content_type(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, ext)| ext) {
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        _ => "image/jpeg",
    }
}

pub fn router() -> Router {
    Router::new().route("/ui/art/{name}", get(serve)).route("/favicon.ico", get(favicon))
}

async fn favicon() -> Response {
    serve(Path("logo.jpg".to_string())).await
}

async fn serve(Path(name): Path<String>) -> Response {
    match ART.iter().find(|(file, _)| *file == name) {
        Some((file, bytes)) => {
            ([(header::CONTENT_TYPE, content_type(file)), (header::CACHE_CONTROL, CACHE)], *bytes).into_response()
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
    async fn serves_every_embedded_image_with_its_type_and_cache() {
        for (name, bytes) in ART {
            let response = get_art(name).await;
            assert_eq!(response.status(), StatusCode::OK, "{name}");
            assert_eq!(response.headers()[header::CONTENT_TYPE], content_type(name));
            assert_eq!(response.headers()[header::CACHE_CONTROL], CACHE);
            assert_eq!(to_bytes(response.into_body(), usize::MAX).await.unwrap().as_ref(), *bytes);
        }
    }

    #[test]
    fn embedded_files_match_their_extension() {
        for (name, bytes) in ART {
            match content_type(name) {
                "image/jpeg" => assert!(bytes.starts_with(&[0xFF, 0xD8]), "{name} is a JPEG"),
                "image/png" => assert!(bytes.starts_with(b"\x89PNG"), "{name} is a PNG"),
                _ => assert!(
                    bytes.starts_with(b"<svg ") && !bytes.windows(7).any(|w| w == b"<script"),
                    "{name} is a plain SVG"
                ),
            }
        }
    }

    #[tokio::test]
    async fn unknown_or_traversing_names_are_not_found() {
        for name in ["missing.jpg", "../secret", "hero.png", ""] {
            assert_eq!(get_art(name).await.status(), StatusCode::NOT_FOUND, "{name}");
        }
    }

    #[tokio::test]
    async fn the_tab_icon_is_the_logo() {
        let response = favicon().await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "image/jpeg");
    }

    #[test]
    fn router_builds() {
        let _ = router();
    }
}

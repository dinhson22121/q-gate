use std::time::Duration;

use reqwest::redirect::Policy;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum BodyError {
    #[error("the response is larger than {0} bytes")]
    TooLarge(usize),
    #[error("{0}")]
    Unreadable(String),
}

pub fn jira_http_client(timeout: Duration) -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder().timeout(timeout).redirect(Policy::none()).build()
}

pub async fn read_body(mut response: reqwest::Response, max_bytes: usize) -> Result<Vec<u8>, BodyError> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| BodyError::Unreadable(e.without_url().to_string()))? {
        if body.len() + chunk.len() > max_bytes {
            return Err(BodyError::TooLarge(max_bytes));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    async fn server_with(response: ResponseTemplate) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET")).and(path("/")).respond_with(response).mount(&server).await;
        server
    }

    fn client() -> reqwest::Client {
        jira_http_client(Duration::from_secs(5)).unwrap()
    }

    #[tokio::test]
    async fn a_body_is_read_up_to_the_limit_and_refused_above_it() {
        let server = server_with(ResponseTemplate::new(200).set_body_string("12345")).await;
        let get = || async { client().get(server.uri()).send().await.unwrap() };
        assert_eq!(read_body(get().await, 5).await.unwrap(), b"12345");
        assert_eq!(read_body(get().await, 4).await.unwrap_err(), BodyError::TooLarge(4));
    }

    #[tokio::test]
    async fn redirects_are_not_followed() {
        let server = server_with(ResponseTemplate::new(302).insert_header("location", "/elsewhere")).await;
        let response = client().get(server.uri()).send().await.unwrap();
        assert_eq!(response.status(), 302);
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
}

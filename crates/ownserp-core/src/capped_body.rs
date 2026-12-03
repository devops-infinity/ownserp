use reqwest::Response;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CappedBody {
    Whole(Vec<u8>),
    Announced(u64),
    Overran,
}

pub(crate) async fn read_body_capped(
    mut response: Response,
    cap: usize,
) -> reqwest::Result<CappedBody> {
    if let Some(length) = response.content_length()
        && u64::try_from(cap).is_ok_and(|cap| length > cap)
    {
        return Ok(CappedBody::Announced(length));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len().saturating_add(chunk.len()) > cap {
            return Ok(CappedBody::Overran);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(CappedBody::Whole(body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

    async fn read(body: &str, cap: usize) -> CappedBody {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;
        let response = reqwest::Client::builder()
            .tls_backend_preconfigured(crate::client::tls_client_config().expect("tls"))
            .no_proxy()
            .build()
            .expect("client")
            .get(server.uri())
            .send()
            .await
            .expect("response");
        read_body_capped(response, cap).await.expect("body")
    }

    #[tokio::test]
    async fn a_body_at_the_cap_is_whole_and_one_byte_more_is_refused_by_its_announced_length() {
        assert_eq!(read("abcd", 4).await, CappedBody::Whole(b"abcd".to_vec()));
        assert_eq!(read("abcde", 4).await, CappedBody::Announced(5));
    }
}

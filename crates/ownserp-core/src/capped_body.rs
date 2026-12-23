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
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

    async fn get(url: &str) -> Response {
        reqwest::Client::builder()
            .tls_backend_preconfigured(crate::outbound::tls_client_config().expect("tls"))
            .no_proxy()
            .build()
            .expect("client")
            .get(url)
            .send()
            .await
            .expect("response")
    }

    async fn read(body: &str, cap: usize) -> CappedBody {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;
        read_body_capped(get(&server.uri()).await, cap)
            .await
            .expect("body")
    }

    async fn serve_chunked_once(
        listener: tokio::net::TcpListener,
        chunks: &'static [&'static str],
    ) {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let mut request = Vec::new();
        let mut buffer = [0u8; 1024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = stream.read(&mut buffer).await.expect("request");
            assert!(read > 0, "the client closed before its request ended");
            request.extend_from_slice(buffer.get(..read).expect("read length"));
        }
        let body: String = chunks
            .iter()
            .map(|chunk| format!("{:x}\r\n{chunk}\r\n", chunk.len()))
            .collect();
        let response = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{body}0\r\n\r\n"
        );
        stream
            .write_all(response.as_bytes())
            .await
            .expect("response");
        let _ = stream.shutdown().await;
    }

    #[tokio::test]
    async fn a_chunked_body_with_no_length_that_grows_past_the_cap_overran() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(serve_chunked_once(listener, &["abcd", "efgh"]));
        let response = get(&format!("http://{address}/")).await;
        assert_eq!(response.content_length(), None);
        assert_eq!(
            read_body_capped(response, 6).await.expect("body"),
            CappedBody::Overran
        );
        server.await.expect("server");
    }

    #[tokio::test]
    async fn a_body_at_the_cap_is_whole_and_one_byte_more_is_refused_by_its_announced_length() {
        assert_eq!(read("abcd", 4).await, CappedBody::Whole(b"abcd".to_vec()));
        assert_eq!(read("abcde", 4).await, CappedBody::Announced(5));
    }
}

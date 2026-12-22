use std::time::Duration;

pub(crate) async fn delayed_search_upstream(delay: Duration, status: u16) -> wiremock::MockServer {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/search"))
        .respond_with(
            wiremock::ResponseTemplate::new(status)
                .set_body_json(serde_json::json!({
                    "organic": [{"title": "first", "link": "https://a.example/", "position": 1}]
                }))
                .set_delay(delay),
        )
        .mount(&server)
        .await;
    server
}

/// Fails when a request sends no user agent, or a header that names this tool.
pub(crate) async fn assert_requests_name_no_tool(server: &wiremock::MockServer) -> usize {
    let requests = server.received_requests().await.expect("recording");
    for request in &requests {
        let headers = format!("{:?}", request.headers).to_lowercase();
        assert!(!headers.contains("ownserp"), "{} {headers}", request.url);
        assert!(!headers.contains("reqwest"), "{} {headers}", request.url);
        assert_eq!(
            request
                .headers
                .get("user-agent")
                .and_then(|agent| agent.to_str().ok()),
            Some("Mozilla/5.0"),
            "{}",
            request.url
        );
    }
    requests.len()
}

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

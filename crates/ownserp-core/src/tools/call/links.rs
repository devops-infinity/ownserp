use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::ToolContext;
use crate::cost::Endpoint;
use crate::projection;

/// How long a second try may hold up an answer that is there already.
pub(super) const SHORT_RESOLVE_WAIT: Duration = Duration::from_secs(10);
// Serper answered one of 15 requests at once with 429, too many requests.
const REQUESTS_SIDE_BY_SIDE: usize = 5;

/// Asks the free resolver for every Google redirect link in these answers, side by side, and puts the addresses it
/// gives in their place. A link without an answer in time stays as it is.
pub(super) async fn resolve_links_in(
    context: &ToolContext,
    answers: &mut [&mut Value],
    wait: Duration,
    cancellation: &CancellationToken,
) {
    let mut links = Vec::new();
    for answer in answers.iter() {
        projection::collect_goto_links(answer, &mut links);
    }
    links.sort_unstable();
    links.dedup();
    let addresses = addresses_of(context, &links, wait, cancellation).await;
    if addresses.is_empty() {
        return;
    }
    for answer in answers {
        projection::replace_links(answer, &addresses);
    }
}

// One request with 15 links took 15 to 23 seconds and brought back a part of them; one for each link took 5 for all.
async fn addresses_of(
    context: &ToolContext,
    links: &[String],
    wait: Duration,
    cancellation: &CancellationToken,
) -> BTreeMap<String, String> {
    let mut addresses = BTreeMap::new();
    if links.is_empty() || wait.is_zero() {
        return addresses;
    }
    let deadline = Instant::now() + wait;
    let mut requests = JoinSet::new();
    for group in links.chunks(links.len().div_ceil(REQUESTS_SIDE_BY_SIDE)) {
        let client = context.client.clone();
        let cancellation = cancellation.clone();
        let group = group.to_vec();
        requests.spawn(async move {
            let organic: Vec<Value> = group.iter().map(|link| json!({ "link": link })).collect();
            let body = json!({ "organic": organic });
            let answer = client
                .post_unnoted(Endpoint::Resolve, &body, wait, &cancellation)
                .await;
            (group, answer)
        });
    }
    while let Ok(Some(finished)) = tokio::time::timeout_at(deadline, requests.join_next()).await {
        match finished {
            Ok((group, Ok(answer))) => addresses.extend(given_addresses(group, &answer)),
            Ok((_, Err(error))) => {
                tracing::debug!(%error, "some redirect links could not be resolved");
            }
            Err(error) => tracing::warn!(%error, "a task that resolves links failed"),
        }
    }
    addresses
}

fn given_addresses(group: Vec<String>, answer: &Value) -> Vec<(String, String)> {
    let given = answer.get("organic").and_then(Value::as_array);
    let Some(given) = given.filter(|given| given.len() == group.len()) else {
        return Vec::new();
    };
    group
        .into_iter()
        .zip(given)
        .filter_map(|(link, entry)| {
            let address = entry.get("link")?.as_str()?;
            let is_address = address.starts_with("https://") || address.starts_with("http://");
            (is_address && !projection::is_google_redirect(address))
                .then(|| (link, address.to_owned()))
        })
        .collect()
}

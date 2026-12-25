use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::ToolContext;
use crate::cost::Endpoint;
use crate::error::{Error, Result};
use crate::projection;
use crate::response::{Note, note};
use crate::text::counted;

const REQUESTS_SIDE_BY_SIDE: usize = 5;

#[derive(Debug, Clone, Copy)]
pub(super) struct LinkWait {
    longest: Duration,
    after_quota: Duration,
}

pub(super) const ANSWER_WAIT: LinkWait = LinkWait {
    longest: Duration::from_secs(10),
    after_quota: Duration::from_secs(3),
};

pub(super) const READING_WAIT: LinkWait = LinkWait {
    longest: Duration::from_secs(20),
    after_quota: Duration::from_secs(20),
};

impl LinkWait {
    pub(super) fn within(self, left: Duration) -> Self {
        Self {
            longest: self.longest.min(left),
            ..self
        }
    }
}

pub(super) async fn resolve_links_in(
    context: &ToolContext,
    answers: &mut [&mut Value],
    wait: LinkWait,
    cancellation: &CancellationToken,
) {
    let mut links = Vec::new();
    for answer in answers.iter() {
        projection::collect_goto_links(answer, &mut links);
    }
    let mut seen = BTreeSet::new();
    links.retain(|link| seen.insert(link.clone()));
    let addresses = addresses_of(context, links.into(), wait, cancellation).await;
    if addresses.is_empty() {
        return;
    }
    for answer in answers {
        projection::replace_links(answer, &addresses);
    }
}

pub(super) fn unresolved_note(answer: &Value) -> Option<Note> {
    let mut links = Vec::new();
    projection::collect_goto_links(answer, &mut links);
    let count = u64::try_from(links.len()).unwrap_or(u64::MAX);
    (count > 0).then(|| {
        Note::new(
            note::LINKS_UNRESOLVED,
            format!(
                "{}, because Serper gives only a few addresses at once",
                counted(
                    count,
                    "link is still a Google redirect",
                    "links are still Google redirects"
                )
            ),
            "pass the one you want to read to the resolve tool, which is free; displayedLink or source names its site",
        )
    })
}

enum Told {
    Address(String),
    QuotaUsed,
    Nothing,
}

async fn addresses_of(
    context: &ToolContext,
    mut open: VecDeque<String>,
    wait: LinkWait,
    cancellation: &CancellationToken,
) -> BTreeMap<String, String> {
    let mut addresses = BTreeMap::new();
    if wait.longest.is_zero() {
        return addresses;
    }
    let mut end = Instant::now() + wait.longest;
    let mut most = REQUESTS_SIDE_BY_SIDE;
    let mut requests = JoinSet::new();
    loop {
        while requests.len() < most
            && let Some(link) = open.pop_front()
        {
            let client = context.client.clone();
            let cancellation = cancellation.clone();
            requests.spawn(async move {
                let body = json!({ "organic": [{ "link": link }] });
                let answer = client
                    .post_unnoted(Endpoint::Resolve, &body, wait.longest, &cancellation)
                    .await;
                (link, told_by(answer))
            });
        }
        let Ok(Some(finished)) = tokio::time::timeout_at(end, requests.join_next()).await else {
            return addresses;
        };
        match finished {
            Ok((link, Told::Address(address))) => {
                addresses.insert(link, address);
            }
            Ok((link, Told::QuotaUsed)) => {
                open.push_back(link);
                most = requests.len();
                end = end.min(Instant::now() + wait.after_quota);
            }
            Ok((_, Told::Nothing)) => {}
            Err(error) => tracing::warn!(%error, "a task that resolves a link failed"),
        }
    }
}

fn told_by(answer: Result<Value>) -> Told {
    let answer = match answer {
        Ok(answer) => answer,
        Err(Error::RateLimited { .. }) => return Told::QuotaUsed,
        Err(error) => {
            tracing::debug!(%error, "a redirect link could not be resolved");
            return Told::Nothing;
        }
    };
    let address = answer
        .pointer("/organic/0/link")
        .and_then(Value::as_str)
        .filter(|address| address.starts_with("https://") || address.starts_with("http://"))
        .filter(|address| !projection::is_google_redirect(address));
    match address {
        Some(address) => Told::Address(address.to_owned()),
        None if answer
            .get("retryAfter")
            .is_some_and(|after| !after.is_null()) =>
        {
            Told::QuotaUsed
        }
        None => Told::Nothing,
    }
}

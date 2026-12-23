use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::error::{Result, cancelled_waiting};
use crate::sync::lock;

const ENTRY_OVERHEAD_BYTES: usize = 128;
pub(crate) const SCRAPE_CACHE_TTL_SECS: u64 = 600;
pub(crate) const SCRAPE_CACHE_MAX_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone)]
pub(crate) struct CachedBody {
    pub(crate) body: Arc<Value>,
    pub(crate) bytes: usize,
}

pub(crate) fn cache_key(tool: &str, args_hash: &str) -> String {
    let caller = crate::caller_policy::scoped_caller().unwrap_or_default();
    format!("{caller}:{tool}:{args_hash}")
}

type FlightAnswer = Option<CachedBody>;
type Flights = HashMap<String, watch::Sender<FlightAnswer>>;

pub(crate) enum Flight<'a> {
    Leader(FlightLead<'a>),
    Follower(FlightWait),
}

pub(crate) struct FlightLead<'a> {
    cache: &'a ResponseCache,
    key: Option<String>,
}

impl FlightLead<'_> {
    pub(crate) fn finish(mut self, answer: &CachedBody) {
        if let Some(key) = self.key.take()
            && let Some(sender) = lock(&self.cache.flights).remove(&key)
        {
            sender.send_replace(Some(answer.clone()));
        }
    }
}

impl Drop for FlightLead<'_> {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            lock(&self.cache.flights).remove(&key);
        }
    }
}

pub(crate) enum Joined<'a> {
    Lead(FlightLead<'a>),
    Shared(CachedBody),
}

pub(crate) struct FlightWait(watch::Receiver<FlightAnswer>);

impl FlightWait {
    pub(crate) async fn answer(mut self, cancellation: &CancellationToken) -> Result<FlightAnswer> {
        loop {
            if let Some(body) = self.0.borrow_and_update().clone() {
                return Ok(Some(body));
            }
            tokio::select! {
                biased;
                () = cancellation.cancelled() => return Err(cancelled_waiting()),
                changed = self.0.changed() => {
                    if changed.is_err() {
                        return Ok(self.0.borrow().clone());
                    }
                }
            }
        }
    }
}

#[derive(Debug)]
struct Entry {
    body: CachedBody,
    stored_at: Instant,
    bytes: usize,
    generation: u64,
}

#[derive(Debug)]
pub(crate) struct ResponseCache {
    state: Mutex<CacheState>,
    flights: Mutex<Flights>,
    ttl: Duration,
    max_bytes: usize,
}

#[derive(Debug)]
struct CacheState {
    entries: HashMap<String, Entry>,
    order: VecDeque<(String, u64)>,
    bytes: usize,
    next_generation: u64,
}

impl ResponseCache {
    pub(crate) fn new(ttl_secs: u64, max_bytes: usize) -> Self {
        Self {
            state: Mutex::new(CacheState {
                entries: HashMap::new(),
                order: VecDeque::new(),
                bytes: 0,
                next_generation: 0,
            }),
            flights: Mutex::new(HashMap::new()),
            ttl: Duration::from_secs(ttl_secs),
            max_bytes,
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.ttl > Duration::ZERO
    }

    pub(crate) fn begin_flight(&self, key: &str) -> Flight<'_> {
        let mut flights = lock(&self.flights);
        if let Some(sender) = flights.get(key) {
            return Flight::Follower(FlightWait(sender.subscribe()));
        }
        let (sender, _) = watch::channel(None);
        flights.insert(key.to_owned(), sender);
        Flight::Leader(FlightLead {
            cache: self,
            key: Some(key.to_owned()),
        })
    }

    pub(crate) async fn join_flight(
        &self,
        key: &str,
        cancellation: &CancellationToken,
    ) -> Result<Joined<'_>> {
        loop {
            match self.begin_flight(key) {
                Flight::Leader(lead) => return Ok(Joined::Lead(lead)),
                Flight::Follower(wait) => {
                    if let Some(body) = wait.answer(cancellation).await? {
                        return Ok(Joined::Shared(body));
                    }
                }
            }
        }
    }

    pub(crate) fn get(&self, key: &str) -> Option<(CachedBody, u64)> {
        self.get_within(key, self.ttl)
    }

    /// The stored answer when it is no older than `max_age`; an older one stays for a caller that takes it.
    pub(crate) fn get_within(&self, key: &str, max_age: Duration) -> Option<(CachedBody, u64)> {
        if !self.enabled() {
            return None;
        }
        let mut state = lock(&self.state);
        let entry = state.entries.get(key)?;
        let age = entry.stored_at.elapsed();
        if age > self.ttl {
            let removed = state.entries.remove(key);
            if let Some(removed) = removed {
                state.bytes = state.bytes.saturating_sub(removed.bytes);
            }
            return None;
        }
        (age <= max_age).then(|| (entry.body.clone(), age.as_secs()))
    }

    #[cfg(test)]
    pub(crate) fn usage(&self) -> (usize, usize) {
        let state = lock(&self.state);
        (state.entries.len(), state.bytes)
    }

    #[cfg(test)]
    pub(crate) fn order_len(&self) -> usize {
        lock(&self.state).order.len()
    }

    pub(crate) fn put(&self, key: String, body: CachedBody) {
        self.put_aged(key, body, Duration::ZERO);
    }

    /// Stores an answer that Serper gave `age` ago, so it ends when the first copy would have.
    pub(crate) fn put_aged(&self, key: String, body: CachedBody, age: Duration) {
        if !self.enabled() {
            return;
        }
        let bytes = body
            .bytes
            .saturating_add(key.len().saturating_mul(2))
            .saturating_add(ENTRY_OVERHEAD_BYTES);
        if bytes > self.max_bytes {
            return;
        }
        let mut state = lock(&self.state);
        if let Some(replaced) = state.entries.remove(&key) {
            state.bytes = state.bytes.saturating_sub(replaced.bytes);
        }
        state.bytes = state.bytes.saturating_add(bytes);
        state.next_generation = state.next_generation.saturating_add(1);
        let generation = state.next_generation;
        state.order.push_back((key.clone(), generation));
        state.entries.insert(
            key,
            Entry {
                body,
                stored_at: Instant::now().checked_sub(age).unwrap_or_else(Instant::now),
                bytes,
                generation,
            },
        );
        while state.bytes > self.max_bytes {
            let Some((oldest, stamp)) = state.order.pop_front() else {
                break;
            };
            if state
                .entries
                .get(&oldest)
                .is_some_and(|entry| entry.generation == stamp)
                && let Some(removed) = state.entries.remove(&oldest)
            {
                state.bytes = state.bytes.saturating_sub(removed.bytes);
            }
        }
        prune_stale_order(&mut state);
    }
}

fn prune_stale_order(state: &mut CacheState) {
    if state.order.len() > state.entries.len().saturating_mul(2).saturating_add(64) {
        state.order.retain(|(key, generation)| {
            state
                .entries
                .get(key)
                .is_some_and(|entry| entry.generation == *generation)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cached(body: Value) -> CachedBody {
        let bytes = serde_json::to_vec(&body).expect("measure").len();
        CachedBody {
            body: Arc::new(body),
            bytes,
        }
    }

    fn store(cache: &ResponseCache, key: &str, body: Value) {
        cache.put(key.to_owned(), cached(body));
    }

    fn lead_and_follow(cache: &ResponseCache) -> (FlightLead<'_>, FlightWait) {
        let lead = leader(cache.begin_flight("k"));
        let wait = follower(cache.begin_flight("k"));
        (lead, wait)
    }

    #[test]
    fn a_disabled_cache_never_stores() {
        let cache = ResponseCache::new(0, 1024);
        store(&cache, "k", json!({"a": 1}));
        assert!(cache.get("k").is_none());
    }

    #[test]
    fn the_byte_cap_evicts_the_oldest_entry() {
        let cache = ResponseCache::new(60, 500);
        let body = cached(json!({"x": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}));
        cache.put("first".to_owned(), body.clone());
        cache.put("second".to_owned(), body.clone());
        cache.put("third".to_owned(), body);
        assert!(cache.get("first").is_none());
        assert!(cache.get("third").is_some());
    }

    #[test]
    fn a_long_run_of_inserts_stays_under_the_byte_cap() {
        let cap = 4 * 1024;
        let cache = ResponseCache::new(600, cap);
        let body = cached(json!({"x": "a".repeat(200)}));
        for index in 0..10_000 {
            cache.put(format!("key-{index}"), body.clone());
        }
        let (entries, bytes) = cache.usage();
        assert!(
            bytes <= cap,
            "cache holds {bytes} bytes against a {cap} cap"
        );
        assert!(entries <= 32, "cache holds {entries} entries");
        assert!(cache.get("key-0").is_none());
        assert!(cache.get("key-9999").is_some());
    }

    #[test]
    fn an_answer_stored_again_keeps_its_age_and_its_end() {
        let cache = ResponseCache::new(60, 1024);
        let age = Duration::from_secs(50);
        cache.put_aged("kept".to_owned(), cached(json!("a")), age);
        let (_, told) = cache.get("kept").expect("still inside its time");
        assert!(told >= 50, "{told}");
        cache.put_aged(
            "over".to_owned(),
            cached(json!("a")),
            Duration::from_secs(61),
        );
        assert!(cache.get("over").is_none(), "a repeat never lengthens it");
    }

    #[test]
    fn an_entry_larger_than_the_cap_is_not_stored() {
        let cache = ResponseCache::new(60, 300);
        store(&cache, "small", json!({"a": 1}));
        cache.put("big".to_owned(), cached(json!({"big": "a".repeat(400)})));
        assert!(
            cache.get("small").is_some(),
            "an oversized entry must not empty the cache"
        );
        assert!(cache.get("big").is_none());
    }

    #[test]
    fn a_poisoned_cache_lock_still_serves() {
        let cache = Arc::new(ResponseCache::new(60, 4096));
        store(&cache, "kept", json!({"a": 1}));
        let poisoner = Arc::clone(&cache);
        let _ = std::thread::spawn(move || {
            let _guard = poisoner.state.lock().expect("lock");
            panic!("poison the cache lock on purpose");
        })
        .join();
        assert!(
            cache.get("kept").is_some(),
            "a poisoned lock must not lose the cache"
        );
        store(&cache, "after", json!({"b": 2}));
        assert!(cache.get("after").is_some());
    }

    #[test]
    fn a_caller_with_a_shorter_window_gets_no_older_answer_and_leaves_it_for_the_others() {
        let cache = ResponseCache::new(60, 4096);
        store(&cache, "k", serde_json::json!({"organic": []}));
        std::thread::sleep(Duration::from_millis(20));
        assert!(cache.get_within("k", Duration::from_millis(5)).is_none());
        assert!(cache.get_within("k", Duration::from_secs(5)).is_some());
        assert!(cache.get("k").is_some());
    }

    #[test]
    fn a_hit_reports_its_age() {
        let cache = ResponseCache::new(60, 1024);
        store(&cache, "k", json!({"a": 1}));
        let (hit, age) = cache.get("k").expect("hit");
        assert_eq!(*hit.body, json!({"a": 1}));
        assert_eq!(hit.bytes, 7);
        assert_eq!(age, 0);
    }

    fn follower(flight: Flight<'_>) -> FlightWait {
        match flight {
            Flight::Follower(wait) => wait,
            Flight::Leader(_) => panic!("a second caller must wait on the first"),
        }
    }

    fn leader(flight: Flight<'_>) -> FlightLead<'_> {
        match flight {
            Flight::Leader(lead) => lead,
            Flight::Follower(_) => panic!("the first caller must lead"),
        }
    }

    #[tokio::test]
    async fn a_follower_gets_the_leader_answer_even_with_the_cache_off_and_nothing_is_stored() {
        let cache = ResponseCache::new(0, 4096);
        let (lead, wait) = lead_and_follow(&cache);
        lead.finish(&cached(json!({"a": 1})));
        let shared = wait
            .answer(&CancellationToken::new())
            .await
            .expect("answer")
            .expect("the leader's body");
        assert_eq!(*shared.body, json!({"a": 1}));
        assert_eq!(shared.bytes, 7);
        assert!(cache.get("k").is_none());
        let _next = leader(cache.begin_flight("k"));
    }

    #[tokio::test]
    async fn a_failed_leader_releases_its_followers_to_call_on_their_own() {
        let cache = ResponseCache::new(60, 4096);
        let (lead, wait) = lead_and_follow(&cache);
        drop(lead);
        let shared = wait
            .answer(&CancellationToken::new())
            .await
            .expect("answer");
        assert!(shared.is_none());
        let _next = leader(cache.begin_flight("k"));
    }

    #[tokio::test]
    async fn a_failed_leader_hands_the_flight_to_exactly_one_follower() {
        let cache = Arc::new(ResponseCache::new(60, 4096));
        let lead = leader(cache.begin_flight("k"));
        let joiners: Vec<_> = (0..4)
            .map(|_| {
                let cache = Arc::clone(&cache);
                tokio::spawn(async move {
                    match cache.join_flight("k", &CancellationToken::new()).await {
                        Ok(Joined::Lead(next)) => {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            next.finish(&cached(json!({"a": 1})));
                            "lead"
                        }
                        Ok(Joined::Shared(_)) => "shared",
                        Err(_) => "error",
                    }
                })
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(lead);
        let mut roles = Vec::new();
        for joiner in joiners {
            roles.push(joiner.await.expect("join"));
        }
        assert_eq!(
            roles.iter().filter(|role| **role == "lead").count(),
            1,
            "{roles:?}"
        );
        assert_eq!(
            roles.iter().filter(|role| **role == "shared").count(),
            3,
            "{roles:?}"
        );
    }

    #[tokio::test]
    async fn a_follower_honors_its_own_cancellation() {
        let cache = ResponseCache::new(60, 4096);
        let (_lead, wait) = lead_and_follow(&cache);
        let cancellation = CancellationToken::new();
        cancellation.cancel();
        let outcome = tokio::time::timeout(Duration::from_secs(1), wait.answer(&cancellation))
            .await
            .expect("a cancelled follower must return at once");
        let Err(cancelled) = outcome else {
            panic!("a cancelled follower has no answer");
        };
        assert_eq!(cancelled.code(), "ownserp.cancelled");
        assert_eq!(cancelled.to_json()["mayBeBilled"], false);
        assert!(!cancelled.may_be_billed());
    }

    #[test]
    fn different_keys_lead_their_own_flights() {
        let cache = ResponseCache::new(60, 4096);
        let _first = leader(cache.begin_flight("a"));
        let _second = leader(cache.begin_flight("b"));
    }

    #[test]
    fn replacing_a_key_does_not_grow_the_order_queue_without_bound() {
        let cache = ResponseCache::new(600, 4096);
        let body = cached(json!({"a": 1}));
        for _ in 0..10_000 {
            cache.put("same-key".to_owned(), body.clone());
        }
        assert!(
            cache.order_len() < 200,
            "the order queue grew to {} entries",
            cache.order_len()
        );
        assert!(cache.get("same-key").is_some());
    }
}

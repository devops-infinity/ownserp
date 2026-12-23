use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::oneshot;

use super::{release_slot, take_slot};
use crate::sync::lock;

/// The places for running requests. One that finds none free waits its turn, and callers take turns.
#[derive(Debug)]
pub(super) struct RequestQueue {
    capacity: usize,
    lines: Mutex<Lines>,
}

#[derive(Debug, Default)]
struct Lines {
    running: usize,
    held: HashMap<String, usize>,
    waiting: Vec<Line>,
    turn: u64,
}

/// The waiting requests of one caller, the oldest first.
#[derive(Debug)]
struct Line {
    caller: String,
    most: usize,
    served_at: u64,
    places: VecDeque<oneshot::Sender<Slot>>,
}

/// A place that a running request holds until it is dropped.
#[derive(Debug)]
pub(super) struct Slot {
    queue: Arc<RequestQueue>,
    caller: String,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let refused = {
            let mut lines = lock(&self.queue.lines);
            lines.running = lines.running.saturating_sub(1);
            release_slot(&mut lines.held, &self.caller);
            self.queue.admit(&mut lines)
        };
        // A client that left between the look and the handover gives its place back here, outside the lock.
        drop(refused);
    }
}

impl RequestQueue {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            capacity,
            lines: Mutex::default(),
        }
    }

    /// The most places that one of several callers may hold, so the others always find one.
    pub(super) fn share(&self) -> usize {
        self.capacity.saturating_sub(self.capacity / 8).max(1)
    }

    pub(super) fn running(&self) -> usize {
        lock(&self.lines).running
    }

    pub(super) fn waiting(&self) -> usize {
        lock(&self.lines)
            .waiting
            .iter()
            .flat_map(|line| &line.places)
            .filter(|place| !place.is_closed())
            .count()
    }

    pub(super) fn is_idle(&self) -> bool {
        self.running() == 0 && self.waiting() == 0
    }

    /// Waits for a place at most as long as `wait`; the caller holds no more than `most` of them.
    pub(super) async fn enter(
        self: &Arc<Self>,
        caller: &str,
        most: usize,
        wait: Duration,
    ) -> Option<Slot> {
        let place = {
            let mut lines = lock(&self.lines);
            if let Some(slot) = self.take(&mut lines, caller, most) {
                return Some(slot);
            }
            let (place, given) = oneshot::channel();
            lines.stand_in_line(caller, most, place);
            given
        };
        tokio::time::timeout(wait, place).await.ok()?.ok()
    }

    // Whoever waits was looked at when the last place came free, so a free place here is nobody else's.
    fn take(self: &Arc<Self>, lines: &mut Lines, caller: &str, most: usize) -> Option<Slot> {
        if lines.running >= self.capacity || !take_slot(&mut lines.held, caller.to_owned(), most) {
            return None;
        }
        lines.running = lines.running.saturating_add(1);
        Some(Slot {
            queue: Arc::clone(self),
            caller: caller.to_owned(),
        })
    }

    /// Hands free places to those who wait, and returns the ones whose taker is gone.
    fn admit(self: &Arc<Self>, lines: &mut Lines) -> Vec<Slot> {
        let mut refused = Vec::new();
        while lines.running < self.capacity {
            let Some((caller, most, place)) = lines.next_in_turn() else {
                break;
            };
            let Some(slot) = self.take(lines, &caller, most) else {
                break;
            };
            refused.extend(place.send(slot).err());
        }
        refused
    }
}

impl Lines {
    fn stand_in_line(&mut self, caller: &str, most: usize, place: oneshot::Sender<Slot>) {
        if let Some(line) = self.waiting.iter_mut().find(|line| line.caller == caller) {
            line.places.retain(|place| !place.is_closed());
            line.places.push_back(place);
            return;
        }
        self.waiting.push(Line {
            caller: caller.to_owned(),
            most,
            served_at: 0,
            places: VecDeque::from([place]),
        });
    }

    /// The oldest request of the caller that runs the least, and among equals of the one served longest ago.
    fn next_in_turn(&mut self) -> Option<(String, usize, oneshot::Sender<Slot>)> {
        for line in &mut self.waiting {
            line.places.retain(|place| !place.is_closed());
        }
        self.waiting.retain(|line| !line.places.is_empty());
        let held = &self.held;
        let holds = |line: &Line| held.get(&line.caller).copied().unwrap_or(0);
        let line = self
            .waiting
            .iter_mut()
            .filter(|line| holds(line) < line.most)
            .min_by_key(|line| (holds(line), line.served_at))?;
        self.turn = self.turn.saturating_add(1);
        line.served_at = self.turn;
        let place = line.places.pop_front()?;
        Some((line.caller.clone(), line.most, place))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(30);

    async fn entered(queue: &Arc<RequestQueue>, caller: &str) -> Slot {
        queue
            .enter(caller, queue.share(), LONG)
            .await
            .expect("a place")
    }

    /// Lets a request of this caller wait, and names the caller in `order` once it gets its place.
    async fn wait_in_line(
        queue: &Arc<RequestQueue>,
        caller: &'static str,
        order: &Arc<Mutex<Vec<&'static str>>>,
    ) -> tokio::task::JoinHandle<Slot> {
        let before = queue.waiting();
        let (line, order) = (Arc::clone(queue), Arc::clone(order));
        let task = tokio::spawn(async move {
            let slot = entered(&line, caller).await;
            lock(&order).push(caller);
            slot
        });
        while queue.waiting() == before {
            tokio::task::yield_now().await;
        }
        task
    }

    #[tokio::test]
    async fn a_full_server_lets_requests_wait_and_callers_take_turns() {
        let queue = Arc::new(RequestQueue::new(2));
        let running = [
            entered(&queue, "alpha").await,
            entered(&queue, "beta").await,
        ];
        let order = Arc::default();
        let mut waiting = Vec::new();
        for caller in ["alpha", "alpha", "alpha", "beta"] {
            waiting.push(wait_in_line(&queue, caller, &order).await);
        }
        assert_eq!((queue.running(), queue.waiting()), (2, 4));
        let [alpha, beta] = running;
        drop(beta);
        let last = waiting.pop().expect("beta waits");
        let beta = last.await.expect("beta");
        assert_eq!(
            *lock(&order),
            ["beta"],
            "one caller's crowd holds up nobody else"
        );
        drop(alpha);
        for next in waiting {
            drop(next.await.expect("alpha"));
        }
        drop(beta);
        assert_eq!(*lock(&order), ["beta", "alpha", "alpha", "alpha"]);
        assert!(queue.is_idle());
        assert!(lock(&queue.lines).held.is_empty());
    }

    #[tokio::test]
    async fn one_caller_holds_at_most_seven_eighths_of_the_places() {
        let queue = Arc::new(RequestQueue::new(8));
        let mut held = Vec::new();
        for _ in 0..7 {
            held.push(entered(&queue, "alpha").await);
        }
        let short = Duration::from_millis(20);
        assert!(queue.enter("alpha", queue.share(), short).await.is_none());
        held.push(entered(&queue, "beta").await);
        assert!(queue.enter("gamma", queue.share(), short).await.is_none());
        assert_eq!(queue.waiting(), 0, "a request that gave up leaves the line");
        drop(held);
        assert!(queue.is_idle());
        assert_eq!(RequestQueue::new(128).share(), 112);
    }

    #[tokio::test]
    async fn a_client_that_leaves_the_line_never_keeps_a_place() {
        let queue = Arc::new(RequestQueue::new(1));
        let running = entered(&queue, "alpha").await;
        let order = Arc::default();
        let gone = wait_in_line(&queue, "beta", &order).await;
        let stays = wait_in_line(&queue, "gamma", &order).await;
        gone.abort();
        assert!(gone.await.is_err());
        drop(running);
        drop(stays.await.expect("gamma"));
        assert_eq!(*lock(&order), ["gamma"]);
        assert!(queue.is_idle());
    }
}

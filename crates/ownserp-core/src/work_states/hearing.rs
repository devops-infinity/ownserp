use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use super::{Entry, OPERATOR, Problem, WorkState, store};
use crate::sync::lock;
use crate::utc::unix_now;

const MAX_AT_ONCE: usize = 5;
const SHOWN_AT_THE_OPENING: usize = 2;
// Each command is a process of its own, so an open problem is said again after a while and not in every one.
const SHELL_SAYS_AGAIN_AFTER_SECS: u64 = 3_600;

/// The key of each problem a listener heard of, with the news id it heard.
type Heard = BTreeMap<String, u64>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ShellMark {
    news_id: u64,
    heard_at: u64,
}

/// What each caller of one server heard, so every new session hears of what is still open.
#[derive(Debug, Clone, Default)]
pub(crate) struct Sessions(Arc<Mutex<BTreeMap<String, Heard>>>);

impl Sessions {
    /// A client of this caller opened a session, which has heard nothing yet.
    pub(crate) fn begin(&self, caller: Option<&str>) {
        lock(&self.0).remove(caller.unwrap_or(OPERATOR));
    }

    /// The problems this caller has not heard yet, the worst first; each is told once until it changes.
    pub(crate) fn take_news(
        &self,
        ledger_dir: &Path,
        caller: Option<&str>,
        may_call: &dyn Fn(&str) -> bool,
    ) -> Vec<Problem> {
        let caller = caller.unwrap_or(OPERATOR);
        let news = self.unheard(ledger_dir, caller);
        mark_told(ledger_dir, caller, &news);
        shown(&news, may_call)
    }

    /// The same for log messages, which a client may drop, so an answer still tells each of them.
    pub(crate) fn take_messages(
        &self,
        ledger_dir: &Path,
        caller: Option<&str>,
        may_call: &dyn Fn(&str) -> bool,
    ) -> Vec<Problem> {
        shown(
            &self.unheard(ledger_dir, caller.unwrap_or(OPERATOR)),
            may_call,
        )
    }

    fn unheard(&self, ledger_dir: &Path, caller: &str) -> Vec<(String, Entry)> {
        let heard = lock(&self.0).get(caller).cloned().unwrap_or_default();
        let news = news_for(ledger_dir, caller, &heard);
        if !news.is_empty() {
            let mut sessions = lock(&self.0);
            let heard = sessions.entry(caller.to_owned()).or_default();
            for (key, entry) in &news {
                heard.insert(key.clone(), entry.news_id);
            }
        }
        news
    }

    /// The same problems without marking them as heard, for an answer that perhaps nobody reads.
    pub(crate) fn peek_news(
        &self,
        ledger_dir: &Path,
        caller: Option<&str>,
        may_call: &dyn Fn(&str) -> bool,
    ) -> Vec<Problem> {
        let caller = caller.unwrap_or(OPERATOR);
        let heard = lock(&self.0).get(caller).cloned().unwrap_or_default();
        shown(&news_for(ledger_dir, caller, &heard), may_call)
    }
}

/// Who a problem is told to: a client of a running server, or a single command in a shell.
#[derive(Debug, Clone)]
pub(crate) enum Listener {
    Session(Sessions),
    Shell,
}

impl Listener {
    pub(crate) fn take_news(
        &self,
        ledger_dir: &Path,
        caller: Option<&str>,
        may_call: &dyn Fn(&str) -> bool,
    ) -> Vec<Problem> {
        match self {
            Self::Session(sessions) => sessions.take_news(ledger_dir, caller, may_call),
            Self::Shell => take_shell_news(ledger_dir, may_call),
        }
    }
}

fn is_news(key: &str, entry: &Entry, caller: &str, heard: &Heard, now: u64) -> bool {
    if !entry.concerns(caller) {
        return false;
    }
    let heard = heard.get(key).copied();
    match entry.state {
        WorkState::Running => false,
        WorkState::Recovered => heard.is_some_and(|heard| heard < entry.news_id),
        WorkState::Happened if entry.is_told_once => {
            heard != Some(entry.news_id) && !entry.told.iter().any(|name| name == caller)
        }
        WorkState::Failing | WorkState::Happened => {
            entry.is_open(now) && heard != Some(entry.news_id)
        }
    }
}

fn all_news_for(ledger_dir: &Path, caller: &str, heard: &Heard) -> Vec<(String, Entry)> {
    let now = unix_now();
    let mut news: Vec<(String, Entry)> = store::current(ledger_dir)
        .into_iter()
        .filter(|(key, entry)| is_news(key, entry, caller, heard, now))
        .collect();
    news.sort_by_key(|(_, entry)| (entry.level, std::cmp::Reverse(entry.last_at)));
    news
}

fn news_for(ledger_dir: &Path, caller: &str, heard: &Heard) -> Vec<(String, Entry)> {
    let mut news = all_news_for(ledger_dir, caller, heard);
    news.truncate(MAX_AT_ONCE);
    news
}

fn shown(news: &[(String, Entry)], may_call: &dyn Fn(&str) -> bool) -> Vec<Problem> {
    news.iter()
        .map(|(_, entry)| entry.problem(may_call))
        .collect()
}

fn mark_told(ledger_dir: &Path, caller: &str, news: &[(String, Entry)]) {
    let told: Vec<&(String, Entry)> = news
        .iter()
        .filter(|(_, entry)| entry.is_told_once)
        .collect();
    if told.is_empty() {
        return;
    }
    for is_of_this_process in [false, true] {
        store::change(ledger_dir, is_of_this_process, |states| {
            let mut has_marked = false;
            for (key, seen) in &told {
                // A state that changed meanwhile is news again.
                if let Some(entry) = states
                    .get_mut(key)
                    .filter(|entry| entry.news_id == seen.news_id)
                {
                    entry.told.push(caller.to_owned());
                    has_marked = true;
                }
            }
            has_marked.then_some(())
        });
    }
}

fn take_shell_news(ledger_dir: &Path, may_call: &dyn Fn(&str) -> bool) -> Vec<Problem> {
    let now = unix_now();
    let heard: Heard = store::current(ledger_dir)
        .iter()
        .filter_map(|(key, entry)| {
            let mark = entry.shell?;
            let is_due = entry.is_open(now)
                && now.saturating_sub(mark.heard_at) >= SHELL_SAYS_AGAIN_AFTER_SECS;
            (!is_due).then(|| (key.clone(), mark.news_id))
        })
        .collect();
    let news = news_for(ledger_dir, OPERATOR, &heard);
    if !news.is_empty() {
        store::change(ledger_dir, false, |states| {
            for (key, seen) in &news {
                if let Some(entry) = states
                    .get_mut(key)
                    .filter(|entry| entry.news_id == seen.news_id)
                {
                    entry.shell = Some(ShellMark {
                        news_id: seen.news_id,
                        heard_at: now,
                    });
                    if entry.is_told_once {
                        entry.told.push(OPERATOR.to_owned());
                    }
                }
            }
            Some(())
        });
    }
    shown(&news, may_call)
}

/// The lines that open the instructions of a session while problems are open; an answer tells them too.
pub(crate) fn opening_problems(
    ledger_dir: &Path,
    caller: Option<&str>,
    may_call: &dyn Fn(&str) -> bool,
) -> Option<String> {
    let news = all_news_for(ledger_dir, caller.unwrap_or(OPERATOR), &Heard::new());
    if news.is_empty() {
        return None;
    }
    let hidden = news.len().saturating_sub(SHOWN_AT_THE_OPENING);
    let mut lines = vec![
        "OwnSERP has open problems. Tell the user in one line each; usage lists all of them:"
            .to_owned(),
    ];
    lines.extend(
        news.iter()
            .take(SHOWN_AT_THE_OPENING)
            .map(|(_, entry)| format!("- {}", entry.problem(may_call).line())),
    );
    if hidden > 0 {
        lines.push(format!("- and {hidden} more"));
    }
    Some(lines.join("\n"))
}

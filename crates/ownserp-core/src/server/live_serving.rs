use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rmcp::model::Tool;

use super::OwnserpHandler;
use super::program_file::{ProgramFile, ProgramNews};
use super::run_once::RunOnceStore;
use super::start_fault::StartFault;
use crate::config::Settings;
use crate::error::{Error, Result, file_label};
use crate::file_stamp::{FileStamp, target_stamp_of};
use crate::sync::lock;
use crate::tools::{self, ToolContext};
use crate::work_states::{
    self, INTERNAL_ERROR, PROFILE, PROGRAM_REPLACED, Report, SETTINGS_UNUSABLE,
};

const RECHECK_EVERY: Duration = Duration::from_secs(1);

/// The settings and tools that a call uses from its start to its end.
#[derive(Debug, Clone)]
pub(super) struct Serving {
    pub(super) context: Arc<ToolContext>,
    pub(super) tools: Arc<Vec<Tool>>,
    pub(super) run_once: Arc<RunOnceStore>,
}

impl Serving {
    fn new(context: ToolContext, tools: Vec<Tool>) -> Self {
        let ledger_dir = context.settings.ledger_dir();
        work_states::mark_cut_off_work(ledger_dir);
        work_states::keep_panics_in(ledger_dir);
        let run_once = RunOnceStore::in_ledger_dir(ledger_dir);
        run_once.prepare();
        Self {
            context: Arc::new(context),
            tools: Arc::new(tools),
            run_once: Arc::new(run_once),
        }
    }
}

#[derive(Debug, Default)]
struct ProfileWatch {
    stamp: Option<FileStamp>,
    has_been_reread: bool,
    is_missing: bool,
    problem: Option<String>,
}

/// What the server serves now; an edited profile replaces it for the calls that start later.
#[derive(Debug)]
pub(super) struct LiveServing {
    serving: Mutex<Serving>,
    profile: Mutex<ProfileWatch>,
    fault: Mutex<Option<Arc<StartFault>>>,
    told_settings: Mutex<Vec<String>>,
}

impl LiveServing {
    pub(super) fn new(context: ToolContext, tools: Vec<Tool>) -> Self {
        Self {
            serving: Mutex::new(Serving::new(context, tools)),
            profile: Mutex::default(),
            fault: Mutex::default(),
            told_settings: Mutex::default(),
        }
    }

    pub(super) fn current(&self) -> Serving {
        lock(&self.serving).clone()
    }

    #[cfg(test)]
    pub(super) fn replace_context(&self, context: ToolContext) {
        lock(&self.serving).context = Arc::new(context);
    }

    /// Keeps the paid tools closed until the settings can be used.
    pub(super) fn close(&self, fault: StartFault) {
        let ledger_dir = self.current().context.settings.ledger_dir().to_path_buf();
        work_states::note_condition(&ledger_dir, &settings_report(), &fault.message());
        *lock(&self.fault) = Some(Arc::new(fault));
    }

    pub(super) fn is_closed(&self) -> bool {
        lock(&self.fault).is_some()
    }

    /// What a server says at its end when its settings could never be used.
    pub(super) fn fault_error(&self) -> Option<Error> {
        lock(&self.fault)
            .as_ref()
            .map(|fault| Error::Config(fault.message()))
    }

    /// Why this tool stays closed; a call tries the settings again first.
    pub(super) fn closed_tool(&self, tool: &str) -> Option<Error> {
        let fault = lock(&self.fault).clone()?;
        let refusal = fault.refusal_of(tool)?;
        (!self.open_again(true)).then_some(refusal)
    }

    /// Opens every tool once the settings that failed at the start can be used.
    fn open_again(&self, is_called: bool) -> bool {
        let Some(fault) = lock(&self.fault).clone() else {
            return true;
        };
        let old = self.current();
        let Some(settings) = fault.try_again(&old.context.settings, is_called) else {
            return false;
        };
        let opened = tools::definitions(&settings)
            .and_then(|tools| Ok((ToolContext::for_server(settings)?, tools)));
        let Ok((context, tools)) = opened else {
            return false;
        };
        context.ledger.adopt_rows(&old.context.ledger);
        work_states::make_own_mark(context.settings.ledger_dir());
        *lock(&self.serving) = Serving::new(context, tools);
        *lock(&self.fault) = None;
        tracing::info!("the settings can be used now, so every tool they allow is open");
        let current = self.current();
        let (before, now) = (
            old.context.settings.ledger_dir(),
            current.context.settings.ledger_dir(),
        );
        if before != now {
            // The list of the folder that is known only now must know what it says is over.
            work_states::note_condition(now, &settings_report(), &fault.message());
            work_states::note_success(before, &[settings_report()]);
        }
        work_states::note_success(now, &[settings_report()]);
        true
    }

    /// Reads the profile again when it changed; a broken one keeps the last good version in force.
    pub(super) fn refresh_profile(&self) {
        if !self.open_again(false) {
            return;
        }
        let settings = self.current().context.settings.clone();
        self.tell_skipped_settings(&settings);
        let Some(path) = settings.profile_path() else {
            return;
        };
        let mut watch = lock(&self.profile);
        let stamp = target_stamp_of(path);
        let is_current = watch.has_been_reread
            && watch.problem.is_none()
            && stamp.as_ref().is_ok_and(|stamp| *stamp == watch.stamp);
        if is_current {
            watch.is_missing = false;
            return;
        }
        // An editor can take the file away for a moment while it saves, and that is no edit.
        let has_vanished = watch.stamp.is_some() && matches!(stamp, Ok(None));
        if has_vanished && !std::mem::replace(&mut watch.is_missing, true) {
            return;
        }
        let is_first = !std::mem::replace(&mut watch.has_been_reread, true);
        let report = Report::new(
            &PROFILE,
            &format!("reading the profile {}", file_label(path)),
        );
        match self.apply_profile(&settings) {
            Ok(()) => {
                watch.stamp = stamp.ok().flatten();
                watch.is_missing = false;
                watch.problem = None;
                work_states::note_success(settings.ledger_dir(), &[report]);
                if !is_first {
                    tracing::info!(
                        "read the profile again; its cache size and time, request time, folders, and listen address count after a restart"
                    );
                }
            }
            Err(error) => {
                let problem = error.problem_text();
                if watch.problem.as_ref() != Some(&problem) {
                    work_states::note_failure(settings.ledger_dir(), &report, &problem);
                }
                watch.problem = Some(problem);
            }
        }
    }

    fn apply_profile(&self, settings: &Settings) -> Result<()> {
        let edited = settings.with_profile_edits()?;
        let tools = tools::definitions(&edited)?;
        let mut serving = lock(&self.serving);
        serving.context = Arc::new(serving.context.with_settings(edited));
        serving.tools = Arc::new(tools);
        Ok(())
    }

    /// Tells each setting that has no effect, and ends the ones that were corrected.
    fn tell_skipped_settings(&self, settings: &Settings) {
        let now = settings.without_effect();
        let mut told = lock(&self.told_settings);
        if *told == now {
            return;
        }
        let ledger_dir = settings.ledger_dir();
        let corrected: Vec<Report> = told
            .iter()
            .filter(|before| !now.contains(before))
            .map(|before| Report::setting(before))
            .collect();
        work_states::note_success(ledger_dir, &corrected);
        for setting in &now {
            work_states::note_condition(ledger_dir, &Report::setting(setting), setting);
        }
        *told = now;
    }
}

fn settings_report() -> Report {
    Report::new(&SETTINGS_UNUSABLE, "").of_this_process()
}

fn note_program(ledger_dir: &std::path::Path) {
    let report = Report::new(&PROGRAM_REPLACED, "").of_this_process();
    match ProgramFile::watched().and_then(ProgramFile::look) {
        Some(ProgramNews::Replaced(message)) => {
            work_states::note_condition(ledger_dir, &report, &message);
        }
        Some(ProgramNews::IsTheSame) => work_states::note_success(ledger_dir, &[report]),
        None => {}
    }
}

/// Looks at everything that can change without a call: the edited files, the ledger, and the program file.
fn look_again(handler: &OwnserpHandler) {
    handler.live.refresh_profile();
    let context = handler.context();
    handler.callers.refresh(Instant::now(), &context.settings);
    context.ledger.recover_if_unhealthy();
    tools::settle_ledger_problem(&context);
    let ledger_dir = context.settings.ledger_dir();
    tools::note_shared_files(ledger_dir);
    note_program(ledger_dir);
}

fn reread_report() -> Report {
    Report::new(&INTERNAL_ERROR, "").at_place("reading the edited files again")
}

/// Looks again every second until the server stops, and sends what is new to a client that takes messages.
pub(super) fn keep_fresh(handler: &OwnserpHandler) {
    let stop = handler.cancellation_token();
    let handler = handler.clone();
    tokio::spawn(async move {
        let mut ticks = tokio::time::interval(RECHECK_EVERY);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut has_told_crash = false;
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                _ = ticks.tick() => {}
            }
            let looking = handler.clone();
            let looked = tokio::task::spawn_blocking(move || look_again(&looking)).await;
            if let Err(error) = looked
                && !std::mem::replace(&mut has_told_crash, true)
            {
                tracing::warn!(%error, "the task that looks at the edited files again crashed");
                let context = handler.context();
                work_states::note_event(
                    context.settings.ledger_dir(),
                    &reread_report().with_effect(
                        "an edited file can count only after a reconnect or a restart",
                    ),
                    "ownserp hit an error of its own, which is a bug",
                );
            }
            handler.send_news().await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch_dir::ScratchDir;
    use crate::server::test_support::test_settings;

    fn serving(scratch: &ScratchDir, profile: &str) -> OwnserpHandler {
        std::fs::write(scratch.profile(), profile).expect("profile");
        let handler = OwnserpHandler::new(test_settings(scratch, &[], false)).expect("handler");
        handler.live.refresh_profile();
        handler
    }

    fn edit(scratch: &ScratchDir, handler: &OwnserpHandler, profile: &str) {
        std::fs::write(scratch.profile(), profile).expect("profile");
        handler.live.refresh_profile();
    }

    fn names(handler: &OwnserpHandler) -> Vec<String> {
        handler
            .tools()
            .iter()
            .map(|tool| tool.name.to_string())
            .collect()
    }

    #[test]
    fn an_edited_profile_counts_for_the_tools_the_numbers_and_the_hosts() {
        let scratch = ScratchDir::new("live-profile");
        let handler = serving(&scratch, "allowed_tools = [\"search\", \"usage\"]\n");
        let before = handler.context();
        edit(
            &scratch,
            &handler,
            "allowed_tools = [\"news\"]\nsession_budget_credits = 7\nper_call_credit_ceiling = 3\nallowed_hosts = [\"api.example.com\"]\ncache_max_bytes = 1024\n",
        );
        assert_eq!(names(&handler), ["news"]);
        assert!(handler.refusal("search").is_some());
        let settings = handler.context().settings.clone();
        assert_eq!(
            settings.session_budget_credits().map(crate::Credits::get),
            Some(7)
        );
        assert_eq!(settings.per_call_credit_ceiling(), Some(3));
        assert_eq!(
            settings.allowed_hosts(),
            Some(&["api.example.com".to_owned()][..])
        );
        assert_ne!(
            settings.cache_max_bytes(),
            1024,
            "it counts after a restart"
        );
        assert!(
            before.settings.allows_tool("search"),
            "a running call keeps its settings"
        );
        edit(&scratch, &handler, "");
        assert_eq!(
            names(&handler).len(),
            18,
            "every tool but batch, which a flag turns off"
        );
        assert_eq!(handler.context().settings.session_budget_credits(), None);
    }

    #[test]
    fn a_broken_profile_keeps_the_last_good_one_and_is_told_until_it_reads_again() {
        let scratch = ScratchDir::new("live-profile-broken");
        let good = "allowed_tools = [\"search\"]\n";
        let handler = serving(&scratch, good);
        let ledger_dir = handler.context().settings.ledger_dir().to_path_buf();
        let session = work_states::Sessions::default();
        let told = || session.take_news(&ledger_dir, None, &|_| true);
        for broken in [
            "allowed_tools = [\"sea",
            "allowed_tools = [\"nope\"]\n",
            "allowed_tools = [\"news\"]\nrequest_timeout_secs = 0\n",
        ] {
            edit(&scratch, &handler, broken);
            assert_eq!(names(&handler), ["search"], "{broken}");
        }
        let notes = told();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert_eq!(notes[0].code, "profile.unusable");
        assert!(
            notes[0].message.contains("the profile profile.toml fails"),
            "{notes:?}"
        );
        std::fs::remove_file(scratch.join("profile.toml")).expect("remove");
        for _ in 0..3 {
            handler.live.refresh_profile();
            assert_eq!(
                names(&handler),
                ["search"],
                "a missing profile opens nothing"
            );
        }
        edit(&scratch, &handler, "allowed_tools = [\"news\"]\n");
        assert_eq!(names(&handler), ["news"]);
        assert_eq!(told()[0].level, work_states::ProblemLevel::Recovered);
    }
}

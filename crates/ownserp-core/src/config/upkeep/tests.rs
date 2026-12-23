use super::edit::{GoneKey, Release};
use super::table::TABLE;
use super::*;
use crate::config::test_support::{environment, load_overrides};
use crate::config::{Overrides, SettingSource};
use crate::scratch_dir::ScratchDir;
use crate::work_states::recorded_problems;

const NEW: &str = "8.1.0";
const OLD_TEXT: &str = "version = 1\n# my prices\npack = \"standard\"   # since May\ncache_ttl_secs = 900\nper_call_credit_ceiling = 30\n\nqps = 50\nenable_batch = false\n";
const NEW_TEXT: &str = "version = 1\n# my prices\npack = \"standard\"   # since May\nper_call_credit_ceiling = 30\n\nenable_batch = false\n";

fn at(time: &str) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(parse_rfc3339(time).expect("a time"))
}

fn before_the_change() -> SystemTime {
    at("2026-10-30T13:49:39Z")
}

fn after_the_change() -> SystemTime {
    at("2026-12-24T08:00:00Z")
}

fn today() -> SystemTime {
    at("2026-12-25T08:00:00Z")
}

fn write_at(path: &Path, text: &str, time: SystemTime) {
    std::fs::write(path, text).expect("write");
    let file = File::options().write(true).open(path).expect("open");
    file.set_modified(time).expect("time");
}

struct Home {
    scratch: ScratchDir,
    state: PathBuf,
    profile: PathBuf,
}

impl Home {
    fn with(label: &str, text: &str) -> Self {
        let scratch = ScratchDir::new(label);
        let profile = scratch.join("config").join("profile.toml");
        std::fs::create_dir(scratch.join("config")).expect("config folder");
        write_at(&profile, text, before_the_change());
        Self {
            state: scratch.join("data"),
            profile,
            scratch,
        }
    }

    fn start(&self, version: &str) -> Option<Update> {
        self.start_at(version, today())
    }

    fn start_at(&self, version: &str, now: SystemTime) -> Option<Update> {
        let upkeep = Upkeep {
            version,
            table: &TABLE,
            state_dir: &self.state,
        };
        upkeep.bring_up_to_date(&self.profile, now)
    }

    fn text(&self) -> String {
        std::fs::read_to_string(&self.profile).expect("profile")
    }

    fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.scratch.join("config"))
            .expect("folder")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }
}

#[test]
fn a_first_start_updates_the_file_once_keeps_the_old_one_and_says_what_changed() {
    let home = Home::with("upkeep-first", OLD_TEXT);
    let update = home.start(NEW).expect("an update");
    assert_eq!(home.text(), NEW_TEXT);
    assert_eq!(home.files(), ["profile.2026-12-25.toml", "profile.toml"]);
    let kept = home.profile.with_file_name("profile.2026-12-25.toml");
    assert_eq!(std::fs::read_to_string(kept).expect("kept"), OLD_TEXT);
    assert_eq!(
        update.message,
        "ownserp 8.1.0 brought profile.toml up to date: removed cache_ttl_secs = 900 (line 4), removed qps (line 7)"
    );
    for part in ["off by default", "qps is gone since 2.0.0", "for 30 days"] {
        assert!(update.effect.contains(part), "{}", update.effect);
    }
    assert_eq!(home.start(NEW), None, "once for each version");
    assert_eq!(home.start("8.2.0"), None, "nothing is left to change");
    assert_eq!(home.text(), NEW_TEXT);
}

#[test]
fn a_value_written_again_stays_in_this_version_and_in_every_later_one() {
    let home = Home::with("upkeep-again", OLD_TEXT);
    assert!(home.start(NEW).is_some());
    for text in ["cache_ttl_secs = 900\n", "cache_ttl_secs = 0\n"] {
        write_at(&home.profile, text, after_the_change());
        assert_eq!(home.start(NEW), None);
        assert_eq!(home.start("8.2.0"), None);
        assert_eq!(home.text(), text);
    }
    write_at(&home.profile, OLD_TEXT, before_the_change());
    let update = home.start("8.3.0").expect("the key that is gone");
    assert_eq!(
        update.message, "ownserp 8.3.0 brought profile.toml up to date: removed qps (line 7)",
        "the old file put back by hand is a choice, and a key that is gone never is one"
    );
}

#[test]
fn an_old_default_written_after_the_default_changed_is_a_choice() {
    for text in ["cache_ttl_secs = 900\n", "cache_ttl_secs = 0\n"] {
        let home = Home::with("upkeep-choice", "");
        write_at(&home.profile, text, after_the_change());
        assert_eq!(home.start(NEW), None);
        assert_eq!(home.text(), text);
    }
}

#[test]
fn a_default_that_changes_later_is_removed_whenever_the_file_was_edited() {
    const LATER: Table = Table {
        gone_keys: &[GoneKey {
            key: "old_name",
            gone_in: "9.0.0",
            new_key: Some("pack"),
            why: "it has a clearer name",
            step: "",
        }],
        old_defaults: &[OldDefault {
            key: "request_timeout_secs",
            value: "30",
            until: Release {
                version: "9.0.0",
                at: "2026-12-24T00:00:00Z",
            },
            new_value: None,
            why: "30 was the default until 9.0.0",
        }],
        ..TABLE
    };
    let home = Home::with("upkeep-later", "");
    write_at(
        &home.profile,
        "old_name = \"scale\"\nrequest_timeout_secs = 30\n",
        after_the_change(),
    );
    assert_eq!(home.start(NEW), None);
    let upkeep = Upkeep {
        version: "9.0.0",
        table: &LATER,
        state_dir: &home.state,
    };
    assert!(upkeep.bring_up_to_date(&home.profile, today()).is_some());
    assert_eq!(home.text(), "pack = \"scale\"\n");
}

#[test]
fn a_broken_a_newer_and_a_missing_file_stay_as_they_are() {
    for text in ["qps = \n", "version = 2\nqps = 5\n"] {
        let home = Home::with("upkeep-untouched", text);
        assert_eq!(home.start(NEW), None);
        assert_eq!(home.text(), text);
        assert_eq!(home.files(), ["profile.toml"]);
    }
    let home = Home::with("upkeep-mended", "qps = \n");
    assert_eq!(home.start(NEW), None);
    write_at(&home.profile, "qps = 5\n", before_the_change());
    assert!(home.start(NEW).is_some(), "a mended file gets its look");

    let home = Home::with("upkeep-newer", "");
    assert_eq!(home.start("9.0.0"), None);
    write_at(&home.profile, OLD_TEXT, before_the_change());
    assert_eq!(home.start(NEW), None, "a newer version looked at it");
    assert_eq!(home.text(), OLD_TEXT);

    std::fs::remove_file(&home.profile).expect("remove");
    assert_eq!(home.start("9.1.0"), None);
    assert_eq!(home.files(), [""; 0]);
}

#[test]
fn a_damaged_memory_starts_again_and_a_newer_one_stops_the_upkeep() {
    let home = Home::with("upkeep-memory", OLD_TEXT);
    std::fs::create_dir(&home.state).expect("state");
    let memory = home.state.join(LOOKS_FILE);
    for newer in ["{\"v\": 9, \"files\": {}}", "{\"v\": 9, \"files\": []}"] {
        std::fs::write(&memory, newer).expect("newer");
        assert_eq!(home.start(NEW), None, "{newer}");
        assert_eq!(home.text(), OLD_TEXT);
        assert_eq!(std::fs::read_to_string(&memory).expect("memory"), newer);
    }
    std::fs::write(&memory, "not json").expect("damaged");
    assert!(home.start(NEW).is_some());
    assert_eq!(home.start(NEW), None);
}

#[test]
fn many_starts_at_once_update_the_file_once() {
    let home = Home::with("upkeep-together", OLD_TEXT);
    let updates: Vec<Option<Update>> = std::thread::scope(|scope| {
        let starts: Vec<_> = (0..8).map(|_| scope.spawn(|| home.start(NEW))).collect();
        starts
            .into_iter()
            .map(|start| start.join().expect("start"))
            .collect()
    });
    assert_eq!(updates.iter().flatten().count(), 1);
    assert_eq!(home.text(), NEW_TEXT);
    assert_eq!(home.files(), ["profile.2026-12-25.toml", "profile.toml"]);
}

#[test]
fn a_start_after_a_kill_in_the_middle_finishes_the_work_and_leaves_nothing_behind() {
    let home = Home::with("upkeep-killed", OLD_TEXT);
    let folder = home.scratch.join("config");
    std::fs::write(folder.join("profile.2026-12-25.toml"), OLD_TEXT).expect("the old file");
    let half = folder.join(temporary_name("profile.toml", 7));
    write_at(&half, "version = 1\n# my pr", before_the_change());
    assert!(home.start(NEW).is_some());
    assert_eq!(home.text(), NEW_TEXT);
    assert_eq!(home.files(), ["profile.2026-12-25.toml", "profile.toml"]);

    std::fs::remove_dir_all(&home.state).expect("killed before it could remember");
    assert_eq!(home.start(NEW), None, "the new file is whole");
    assert_eq!(home.text(), NEW_TEXT);
}

#[test]
fn an_old_file_never_replaces_another_one_and_goes_after_its_time() {
    let home = Home::with("upkeep-old-file", OLD_TEXT);
    let taken = home.profile.with_file_name("profile.2026-12-25.toml");
    std::fs::write(&taken, "a file of the user").expect("taken");
    assert!(home.start(NEW).is_some());
    let kept = home.profile.with_file_name("profile.2026-12-25-2.toml");
    assert_eq!(std::fs::read_to_string(&kept).expect("kept"), OLD_TEXT);
    let days = |count: u64| today() + Duration::from_secs(count * SECONDS_PER_DAY);
    assert_eq!(home.start_at(NEW, days(29)), None);
    assert!(kept.exists());
    assert_eq!(home.start_at(NEW, days(30)), None);
    assert!(!kept.exists());
    assert!(taken.exists());
    assert_eq!(home.text(), NEW_TEXT);
}

#[cfg(unix)]
#[test]
fn the_mode_and_a_link_stay_and_a_read_only_file_is_not_touched() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    let set_mode = |path: &Path, mode: u32| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("mode");
    };
    let mode_of = |path: &Path| std::fs::metadata(path).expect("stat").mode() & 0o777;
    let mut home = Home::with("upkeep-access", OLD_TEXT);
    let real = home.profile.clone();
    let owner = std::fs::metadata(&real).expect("stat");
    set_mode(&real, 0o644);
    home.profile = home.scratch.join("link.toml");
    symlink(&real, &home.profile).expect("link");
    assert!(home.start(NEW).is_some());
    assert!(home.profile.is_symlink());
    assert_eq!(std::fs::read_to_string(&real).expect("real"), NEW_TEXT);
    assert_eq!(mode_of(&real), 0o644);
    let now = std::fs::metadata(&real).expect("stat");
    assert_eq!((now.uid(), now.gid()), (owner.uid(), owner.gid()));
    assert_eq!(
        mode_of(&real.with_file_name("profile.2026-12-25.toml")),
        0o600
    );

    let home = Home::with("upkeep-read-only", OLD_TEXT);
    set_mode(&home.profile, 0o444);
    assert_eq!(home.start(NEW), None);
    assert_eq!(home.text(), OLD_TEXT);
    assert_eq!(home.files(), ["profile.toml"]);
    set_mode(&home.profile, 0o600);

    if owner.uid() != 0 {
        let folder = home.scratch.join("config");
        set_mode(&folder, 0o500);
        assert_eq!(home.start(NEW), None, "its folder takes no new file");
        set_mode(&folder, 0o700);
        assert_eq!(home.text(), OLD_TEXT);
        let of_root = std::fs::metadata("/").expect("stat");
        assert!(!is_ours_to_write(&of_root), "another user owns it");
    }
    assert!(
        home.start(NEW).is_some(),
        "it gets its look once it can be written"
    );
}

#[test]
fn a_start_with_the_variables_of_a_process_updates_the_profile_and_records_it() {
    let home = Home::with("upkeep-process", "");
    let folder = home.scratch.join("config").join("ownserp");
    std::fs::create_dir(&folder).expect("folder");
    let profile = folder.join("profile.toml");
    write_at(
        &profile,
        &OLD_TEXT.replace("\nqps", "\nrequire_token = false\nqps"),
        before_the_change(),
    );
    let pairs = [
        ("XDG_CONFIG_HOME", home.scratch.join("config")),
        ("XDG_DATA_HOME", home.scratch.join("share")),
    ]
    .map(|(name, folder)| (name, folder.display().to_string()));
    let pairs: Vec<(&str, &str)> = pairs
        .iter()
        .map(|(name, folder)| (*name, folder.as_str()))
        .collect();
    let variables = environment(&pairs);
    for _ in 0..2 {
        crate::config::resolve::keep_settings_up_to_date(&Overrides::default(), &|name| {
            variables.get(name).cloned()
        });
    }
    let settings = load_overrides(Overrides::default(), &pairs).expect("the profile loads");
    assert_eq!(settings.cache_ttl_secs(), 21_600);
    assert_eq!(settings.source("cache_ttl_secs"), SettingSource::Default);
    assert_eq!(settings.source("pack"), SettingSource::Profile);
    assert!(!settings.enable_batch(), "a closed tool stays closed");
    let recorded = recorded_problems(settings.ledger_dir());
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(
        (recorded[0].code.as_str(), recorded[0].count),
        ("settings.updated", 1)
    );
    let line = recorded[0].line();
    for part in [
        "cache_ttl_secs = 900 (line 4)",
        "require_token",
        "token create",
    ] {
        assert!(line.contains(part), "{line}");
    }
    assert!(
        !line.contains("false"),
        "a value is shown only when it is an old default"
    );
}

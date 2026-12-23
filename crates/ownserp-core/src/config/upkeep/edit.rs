use std::ops::Range;

use toml::de::DeTable;

/// A release that changed a default, and when.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Release {
    pub(crate) version: &'static str,
    pub(crate) at: &'static str,
}

/// A key that an earlier release read and today's release does not.
#[derive(Debug, Clone, Copy)]
pub(crate) struct GoneKey {
    pub(crate) key: &'static str,
    pub(crate) gone_in: &'static str,
    /// The name that took its place and keeps its value; None removes the line.
    pub(crate) new_key: Option<&'static str>,
    pub(crate) why: &'static str,
    /// What is left for the user to do, or nothing.
    pub(crate) step: &'static str,
}

/// A value that says nothing today, because it only wrote down how an earlier release worked.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OldDefault {
    pub(crate) key: &'static str,
    /// The value as TOML text, such as `900` or `"year"`.
    pub(crate) value: &'static str,
    pub(crate) until: Release,
    /// The form of today, as TOML text; None removes the line, so that today's default counts.
    pub(crate) new_value: Option<&'static str>,
    pub(crate) why: &'static str,
}

/// What earlier releases knew about one settings file.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Table {
    /// The key that names the form of the file, and the only form this program edits.
    pub(crate) form_key: &'static str,
    pub(crate) form: i64,
    pub(crate) gone_keys: &'static [GoneKey],
    pub(crate) old_defaults: &'static [OldDefault],
}

/// A settings file in the form of today, with what changed and why, for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Edited {
    pub(super) text: String,
    pub(super) changes: Vec<String>,
    pub(super) reasons: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Reading {
    /// It has no form that this program may edit: it cannot be parsed, or another version wrote it.
    NotOurs,
    Current,
    Edited(Edited),
}

struct Line<'a> {
    key: &'a str,
    key_span: Range<usize>,
    value_span: Range<usize>,
    number: usize,
}

/// Reads the file and edits only the lines that the table names; every other byte stays.
pub(super) fn read(
    text: &str,
    table: &Table,
    is_left_over: impl Fn(&OldDefault) -> bool,
) -> Reading {
    let (Ok(document), Ok(before)) = (DeTable::parse(text), text.parse::<toml::Table>()) else {
        return Reading::NotOurs;
    };
    let is_our_form = before
        .get(table.form_key)
        .is_none_or(|form| form.as_integer() == Some(table.form));
    if !is_our_form {
        return Reading::NotOurs;
    }
    let mut edit = Edit {
        text,
        after: before.clone(),
        before,
        replacements: Vec::new(),
        changes: Vec::new(),
        reasons: Vec::new(),
    };
    let mut lines: Vec<Line<'_>> = document
        .get_ref()
        .iter()
        .map(|(key, value)| Line {
            key: key.get_ref(),
            key_span: key.span(),
            value_span: value.span(),
            number: line_number(text, key.span().start),
        })
        .collect();
    lines.sort_by_key(|line| line.key_span.start);
    for line in &lines {
        edit.look_at(line, table, &is_left_over);
    }
    edit.finish()
}

fn line_number(text: &str, position: usize) -> usize {
    text.get(..position)
        .map_or(0, |above| above.matches('\n').count())
        .saturating_add(1)
}

struct Edit<'a> {
    text: &'a str,
    before: toml::Table,
    after: toml::Table,
    replacements: Vec<(Range<usize>, &'static str)>,
    changes: Vec<String>,
    reasons: Vec<String>,
}

impl Edit<'_> {
    fn look_at(
        &mut self,
        line: &Line<'_>,
        table: &Table,
        is_left_over: &impl Fn(&OldDefault) -> bool,
    ) {
        let (key, number) = (line.key, line.number);
        // No setting was ever a section, so one with the name of a setting is not ours to edit.
        let Some(value) = self
            .before
            .get(key)
            .filter(|value| !value.is_table())
            .cloned()
        else {
            return;
        };
        let gone = table.gone_keys.iter().find(|gone| gone.key == key);
        if let Some(gone) = gone {
            let step = if gone.step.is_empty() { "" } else { "; " };
            self.because(format!(
                "{key} is gone since {}, because {}{step}{}",
                gone.gone_in, gone.why, gone.step
            ));
        }
        let new_key = gone.and_then(|gone| gone.new_key);
        // When the new name stands in the file too, its value is the newer choice.
        let is_replaced = new_key.is_some_and(|new_key| self.before.contains_key(new_key));
        if gone.is_some() && (new_key.is_none() || is_replaced) {
            self.changes.push(format!("removed {key} (line {number})"));
            return self.remove(line);
        }
        let old = table.old_defaults.iter().find(|old| {
            old.key == new_key.unwrap_or(key)
                && parsed(old.value).as_ref() == Some(&value)
                && is_left_over(old)
        });
        if let Some(old) = old {
            self.because(old.why.to_owned());
            let Some(new_value) = old.new_value else {
                self.changes
                    .push(format!("removed {key} = {} (line {number})", old.value));
                return self.remove(line);
            };
            self.changes.push(format!(
                "changed {key} from {} to {new_value} (line {number})",
                old.value
            ));
            self.replacements.push((line.value_span.clone(), new_value));
            if let (Some(kept), Some(new_value)) = (self.after.get_mut(key), parsed(new_value)) {
                *kept = new_value;
            }
        }
        if let Some(new_key) = new_key {
            self.changes
                .push(format!("renamed {key} to {new_key} (line {number})"));
            self.replacements.push((line.key_span.clone(), new_key));
            if let Some(value) = self.after.remove(key) {
                self.after.insert(new_key.to_owned(), value);
            }
        }
    }

    fn because(&mut self, reason: String) {
        if !self.reasons.contains(&reason) {
            self.reasons.push(reason);
        }
    }

    fn remove(&mut self, line: &Line<'_>) {
        let start = self
            .text
            .get(..line.key_span.start)
            .and_then(|above| above.rfind('\n'))
            .map_or(0, |newline| newline.saturating_add(1));
        let end = self
            .text
            .get(line.value_span.end..)
            .and_then(|below| below.find('\n'))
            .map_or(self.text.len(), |newline| {
                line.value_span
                    .end
                    .saturating_add(newline)
                    .saturating_add(1)
            });
        self.replacements.push((start..end, ""));
        self.after.remove(line.key);
    }

    fn finish(mut self) -> Reading {
        if self.replacements.is_empty() {
            return Reading::Current;
        }
        self.replacements.sort_by_key(|(span, _)| span.start);
        let mut text = String::with_capacity(self.text.len());
        let mut copied_to = 0;
        for (span, new) in &self.replacements {
            text.push_str(self.text.get(copied_to..span.start).unwrap_or_default());
            text.push_str(new);
            copied_to = span.end;
        }
        text.push_str(self.text.get(copied_to..).unwrap_or_default());
        // A file that does not read back as exactly the wanted settings is never written.
        if text.parse::<toml::Table>().ok() != Some(self.after) {
            return Reading::NotOurs;
        }
        Reading::Edited(Edited {
            text,
            changes: self.changes,
            reasons: self.reasons,
        })
    }
}

fn parsed(value: &str) -> Option<toml::Value> {
    format!("value = {value}")
        .parse::<toml::Table>()
        .ok()?
        .remove("value")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::upkeep::table::TABLE;

    fn edited(text: &str, table: &Table) -> Edited {
        match read(text, table, |_| true) {
            Reading::Edited(edited) => edited,
            other => panic!("{text}: {other:?}"),
        }
    }

    #[test]
    fn each_entry_of_the_table_removes_its_line_and_nothing_else() {
        let lines = TABLE
            .gone_keys
            .iter()
            .map(|gone| (gone.key, "7", gone.why))
            .chain(
                TABLE
                    .old_defaults
                    .iter()
                    .map(|old| (old.key, old.value, old.why)),
            );
        for (key, value, why) in lines {
            let text = format!("version = 1\n# mine\n{key} = {value} # note\n\npack = \"scale\"\n");
            let edited = edited(&text, &TABLE);
            assert_eq!(edited.text, "version = 1\n# mine\n\npack = \"scale\"\n");
            assert_eq!(edited.changes.len(), 1, "{:?}", edited.changes);
            assert!(edited.changes[0].starts_with(&format!("removed {key}")));
            assert!(edited.changes[0].ends_with("(line 3)"));
            assert!(edited.reasons[0].contains(why), "{:?}", edited.reasons);
        }
    }

    #[test]
    fn a_value_that_never_was_a_default_and_every_access_rule_stay() {
        for text in [
            "",
            "cache_ttl_secs = 600\n",
            "cache_ttl_secs = 21600\n",
            "enable_batch = false\nhttp = false\nbind = \"127.0.0.1:8777\"\n",
            "allowed_tools = [\"usage\"]\nallowed_hosts = [\"localhost\"]\n",
            "token_store = \"/srv/tokens.json\"\nledger_dir = \"/srv/ledger\"\n",
            "per_call_credit_ceiling = 10\nsession_budget_credits = 500\npack = \"starter\"\n",
            "unknown_key = 1\n[qps]\nx = 1\n",
        ] {
            assert_eq!(read(text, &TABLE, |_| true), Reading::Current, "{text}");
        }
        let left = read("cache_ttl_secs = 900\n", &TABLE, |_| false);
        assert_eq!(left, Reading::Current, "a value written again stays");
    }

    #[test]
    fn a_file_that_cannot_be_parsed_or_has_another_form_is_not_ours() {
        for text in [
            "qps = \n",
            "qps = 1\nqps = 2\n",
            "version = 2\nqps = 1\n",
            "version = \"1\"\nqps = 1\n",
        ] {
            assert_eq!(read(text, &TABLE, |_| true), Reading::NotOurs, "{text}");
        }
    }

    #[test]
    fn windows_line_ends_long_values_and_a_missing_last_newline_are_kept_whole() {
        let text = "pack = \"scale\"\r\ntrusted_proxies = [\r\n  \"10.0.0.0/8\", # office\r\n]\r\nhttp = true\r\nqps = 5";
        let edited = edited(text, &TABLE);
        assert_eq!(edited.text, "pack = \"scale\"\r\nhttp = true\r\n");
        assert_eq!(
            edited.changes,
            ["removed trusted_proxies (line 2)", "removed qps (line 6)"]
        );
    }

    const NAMED: Table = Table {
        form_key: "version",
        form: 1,
        gone_keys: &[GoneKey {
            key: "hosts",
            gone_in: "2.0.0",
            new_key: Some("allowed_hosts"),
            why: "it has a clearer name",
            step: "",
        }],
        old_defaults: &[OldDefault {
            key: "allowed_hosts",
            value: "\"any\"",
            until: Release {
                version: "2.0.0",
                at: "2026-01-01T00:00:00Z",
            },
            new_value: Some("[\"*\"]"),
            why: "it is a list now",
        }],
    };

    #[test]
    fn a_renamed_key_keeps_its_value_and_an_old_form_gets_the_new_one() {
        assert_eq!(
            edited("  hosts = [\"a\"] # mine\n", &NAMED).text,
            "  allowed_hosts = [\"a\"] # mine\n"
        );
        let both = edited("hosts = \"any\"\n", &NAMED);
        assert_eq!(both.text, "allowed_hosts = [\"*\"]\n");
        assert_eq!(both.changes.len(), 2, "{:?}", both.changes);
        assert_eq!(
            edited("hosts = [\"a\"]\nallowed_hosts = [\"b\"]\n", &NAMED).text,
            "allowed_hosts = [\"b\"]\n",
            "the new name counts when both stand in the file"
        );
    }
}
